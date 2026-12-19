use super::*;
use windows::Win32::UI::WindowsAndMessaging::{USER_TIMER_MAXIMUM, USER_TIMER_MINIMUM};

fn hibernate_deadline(
    config: &AppConfig,
    desired: PlaybackState,
    occluded_since: Option<Instant>,
) -> Option<Instant> {
    if desired != PlaybackState::Paused || config.manual_paused || config.hibernate_delay_secs == 0 {
        return None;
    }
    occluded_since?.checked_add(Duration::from_secs(u64::from(config.hibernate_delay_secs)))
}

impl DaemonState {
    pub(super) fn schedule_occlusion_eval(&mut self) {
        if !self.debounce_armed {
            self.debounce_armed = true;
            // Fast 50ms reaction when waking back from occlusion/sleep for snappy desktop handoff;
            // 150ms debounce when active to ignore transient focus changes without flicker.
            let delay_ms = if self.occluded_since.is_some() || self.slot.is_none() {
                50
            } else {
                150
            };
            unsafe {
                let _ = SetTimer(self.ctrl_hwnd, TIMER_OCCLUSION_DEBOUNCE, delay_ms, None);
            }
        }
    }

    pub(super) fn ensure_mf_started(&mut self) -> bool {
        if self.mf_started {
            return true;
        }
        let ok = unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok() };
        if ok {
            self.mf_started = true;
        }
        ok
    }

    pub(super) fn sync_hibernate_timer(&mut self, deadline: Option<Instant>) {
        // Geometry checks and WinEvents leave the original occlusion deadline intact.
        if self.hibernate_deadline == deadline {
            return;
        }
        if self.hibernate_deadline.take().is_some() {
            unsafe {
                let _ = KillTimer(self.ctrl_hwnd, TIMER_HIBERNATE_CHECK);
            }
        }
        if let Some(due) = deadline {
            let delay_ms = due
                .saturating_duration_since(Instant::now())
                .as_nanos()
                .div_ceil(1_000_000)
                .clamp(USER_TIMER_MINIMUM.into(), USER_TIMER_MAXIMUM.into()) as u32;
            if unsafe { SetTimer(self.ctrl_hwnd, TIMER_HIBERNATE_CHECK, delay_ms, None) } != 0 {
                self.hibernate_deadline = Some(due);
            }
        }
    }

    pub(super) fn disarm_deep_sleep_timer(&mut self) {
        if self.deep_sleep_timer_armed {
            self.deep_sleep_timer_armed = false;
            unsafe {
                let _ = KillTimer(self.ctrl_hwnd, TIMER_DEEP_SLEEP);
            }
        }
    }

    pub(super) fn arm_deep_sleep_timer(&mut self, delay_ms: u32) {
        if !self.deep_sleep_timer_armed && (self.gpu.is_some() || self.slot.is_some()) {
            self.deep_sleep_timer_armed = true;
            unsafe {
                let _ = SetTimer(self.ctrl_hwnd, TIMER_DEEP_SLEEP, delay_ms, None);
            }
        }
    }

    pub(super) fn sync_active_fs_guard(&mut self, should_guard: bool) {
        if should_guard && !self.active_fs_guard_armed {
            self.active_fs_guard_armed = true;
            unsafe {
                // Coalescable 2s timer with 500ms kernel slack: catches keyboard-only F11 /
                // Win+Up / Win+Down geometry changes (both enter & exit) without waking CPU
                // cores out of C-states, and is completely disarmed on lock/display-off/pause.
                if SetCoalescableTimer(self.ctrl_hwnd, TIMER_ACTIVE_FS_GUARD, 2000, None, 500) == 0
                {
                    let _ = SetTimer(self.ctrl_hwnd, TIMER_ACTIVE_FS_GUARD, 2000, None);
                }
            }
        } else if !should_guard && self.active_fs_guard_armed {
            self.active_fs_guard_armed = false;
            unsafe {
                let _ = KillTimer(self.ctrl_hwnd, TIMER_ACTIVE_FS_GUARD);
            }
        }
    }

    /// Re-verifies whether the primary monitor is still dormant right when `TIMER_DEEP_SLEEP`
    /// fires, preventing a spurious GPU teardown if the user Alt-Tabbed back to desktop right
    /// before the 150ms occlusion debounce settled.
    pub(super) fn maybe_enter_deep_sleep(&mut self) {
        self.disarm_deep_sleep_timer();
        let now = Instant::now();
        let power = self.power_watcher.state;
        let has_video = !self.config.video_path.is_empty();
        let desc = self
            .slot
            .as_ref()
            .map(|s| s.desc.clone())
            .or_else(|| self.last_primary_desc.clone())
            .or_else(primary_monitor);

        if let Some(primary_desc) = desc {
            let ignore: [HWND; 3] = [
                self.slot
                    .as_ref()
                    .map(|s| s.host.hwnd)
                    .unwrap_or_default(),
                self.screensaver_hwnd(),
                self.ctrl_hwnd,
            ];
            let rules = AppRules {
                force_hibernate: &self.config.force_hibernate_apps,
                ignore_occlusion: &self.config.ignore_occlusion_apps,
            };
            let occ = compute_primary_occlusion(
                &primary_desc,
                self.config.occlusion_mode,
                &ignore,
                &rules,
            );
            let (desired, _) = evaluate_eco_state(
                &self.config,
                has_video,
                power,
                occ,
                self.occluded_since,
                now,
            );
            if !matches!(desired, PlaybackState::Hibernated | PlaybackState::NoVideo) {
                self.evaluate_primary_monitor();
                self.refresh_telemetry();
                return;
            }
        }
        self.enter_deep_sleep();
    }

    pub(super) fn occlusion_guard_needed(&self) -> bool {
        let power = self.power_watcher.state;
        !self.config.video_path.is_empty()
            && !self.config.manual_paused
            && !power.display_off
            && !power.session_locked
            && !power.system_suspended
            && !power.remote_session
            && !(power.battery_saver && self.config.pause_on_battery_saver)
            && !(power.on_battery && self.config.battery_policy == BatteryPolicy::Pause)
    }

    pub(super) fn sync_effective_eco_qos(&mut self) {
        // If an over-spec video (e.g. >4096px wide H.264) silently falls back to CPU software
        // decoding inside Media Foundation, temporarily lift process-wide EcoQoS during active
        // playback so MF's internal software worker threads aren't throttled onto E-cores.
        let sw_active = self.slot.as_ref().is_some_and(|s| {
            let snap = s.player.snapshot();
            matches!(
                snap.state,
                PlaybackState::Active | PlaybackState::EcoThrottled
            ) && snap.video_w > 0
                && !snap.hw_decode
        });
        let want_eco = self.config.eco_qos && !sw_active;
        if self.effective_eco_qos != want_eco {
            self.effective_eco_qos = want_eco;
            set_eco_qos(want_eco);
        }
    }

    pub(super) fn record_flight(&self, to: &'static str, reason: &'static str, force: bool) {
        let mem_mb = current_working_set_mb();
        let vram_mb = self.gpu.as_ref().map(|g| g.current_vram_mb()).unwrap_or(0.0);
        if let Ok(mut f) = self.flight.write() {
            f.record(to, reason, mem_mb, vram_mb, force);
        }
    }

    /// True Zero-VRAM Deep Sleep: tears down `MonitorPlayer`, `WallpaperHostWindow`, `IDCompositionDevice`,
    /// `ID3D11Device`, and `MFShutdown()` so 3A games / AI / lock-screen see literally `0.0 MB` VRAM
    /// (reclaiming even the 14-65 MB D3D11 driver context overhead on iGPU/RTX dGPUs!).
    pub(super) fn enter_deep_sleep(&mut self) {
        self.finish_exit_screensaver();
        self.screensaver_active = false;
        self.sync_screensaver_idle_timer();
        self.sync_hibernate_timer(None);
        self.disarm_deep_sleep_timer();
        let keep_guard = self.occlusion_guard_needed();
        self.sync_active_fs_guard(keep_guard);
        if self.slot.is_none() && self.gpu.is_none() {
            return;
        }
        if let Some(ref s) = self.slot {
            self.last_primary_desc = Some(s.desc.clone());
        }
        self.slot = None;
        self.gpu = None;
        if self.mf_started {
            unsafe {
                let _ = MFShutdown();
            }
            self.mf_started = false;
        }
        self.sync_effective_eco_qos();
        crate::player::trim_working_set();
        self.record_flight("DeepSleep", "deep_sleep_teardown", false);
        self.refresh_telemetry();
    }

    /// Seamlessly rebuilds `MFStartup` + display-affinity `GpuContext` + primary host window when
    /// waking from Zero-VRAM Deep Sleep back to a visible desktop (~50 ms + snappy 140 ms DWM fade-in).
    pub(super) fn wake_from_deep_sleep(&mut self, desired: PlaybackState, fps_cap: u32) -> bool {
        self.disarm_deep_sleep_timer();
        // Temporarily lift EcoQoS during cold GPU/DComp/MF wake so battery-mode E-core throttling
        // never delays desktop transition; `sync_effective_eco_qos()` re-arms right after wake.
        if self.effective_eco_qos {
            self.effective_eco_qos = false;
            set_eco_qos(false);
        }
        if !self.ensure_mf_started() {
            self.sync_effective_eco_qos();
            return false;
        }
        let primary_rc = primary_monitor()
            .or_else(|| self.last_primary_desc.clone())
            .map(|m| m.rect);
        let gpu = if let Some(ref existing) = self.gpu {
            Arc::clone(existing)
        } else {
            match GpuContext::new_for_display(self.config.prefer_igpu, primary_rc) {
                Ok(new_gpu) => {
                    self.last_adapter_name = new_gpu.adapter_name.clone();
                    self.last_is_low_power_gpu = new_gpu.is_low_power_gpu;
                    let arc = Arc::new(new_gpu);
                    self.gpu = Some(Arc::clone(&arc));
                    arc
                }
                Err(_) => {
                    self.sync_effective_eco_qos();
                    unsafe {
                        let _ = SetTimer(self.ctrl_hwnd, TIMER_GPU_RETRY, 1500, None);
                    }
                    return false;
                }
            }
        };

        let (topology, slot) =
            build_primary_slot(&gpu, &self.config, self.ctrl_hwnd, desired, fps_cap, None);
        self.topology = topology;
        if let Some(ref s) = slot {
            self.last_primary_desc = Some(s.desc.clone());
        }
        self.slot = slot;
        self.sync_effective_eco_qos();
        self.record_flight(playback_state_tag(desired), "wake_deep_sleep", true);
        true
    }

    pub(super) fn evaluate_primary_monitor(&mut self) {
        let now = Instant::now();
        let power = self.power_watcher.state;

        let desc = self
            .slot
            .as_ref()
            .map(|s| s.desc.clone())
            .or_else(|| self.last_primary_desc.clone())
            .or_else(primary_monitor);

        let Some(primary_desc) = desc else {
            self.sync_hibernate_timer(None);
            self.sync_active_fs_guard(false);
            return;
        };
        self.last_primary_desc = Some(primary_desc.clone());

        let ignore: [HWND; 3] = [
            self.slot
                .as_ref()
                .map(|s| s.host.hwnd)
                .unwrap_or_default(),
            self.screensaver_hwnd(),
            self.ctrl_hwnd,
        ];
        let rules = AppRules {
            force_hibernate: &self.config.force_hibernate_apps,
            ignore_occlusion: &self.config.ignore_occlusion_apps,
        };
        let occ = compute_primary_occlusion(
            &primary_desc,
            self.config.occlusion_mode,
            &ignore,
            &rules,
        );

        if occ.occluded {
            if self.occluded_since.is_none() {
                self.occluded_since = Some(now);
            }
        } else {
            self.occluded_since = None;
        }

        let has_video = !self.config.video_path.is_empty();
        let (desired, fps_cap) = evaluate_eco_state(
            &self.config,
            has_video,
            power,
            occ,
            self.occluded_since,
            now,
        );

        if self.screensaver_active {
            // The screensaver covers other windows but still follows power policy.
            if let Some((state, limit)) = visible_playback(&self.config, power)
                .filter(|_| has_video && !occ.any_fullscreen && !occ.force_hibernate)
            {
                self.sync_hibernate_timer(None);
                self.disarm_deep_sleep_timer();
                if let Some(ref slot) = self.slot {
                    slot.player.set_state(state, limit);
                }
                self.sync_effective_eco_qos();
                self.sync_screensaver_idle_timer();
                return;
            }
            self.exit_screensaver();
            return; // exit_screensaver re-evaluates desktop visibility.
        }

        let is_dormant = matches!(desired, PlaybackState::Hibernated | PlaybackState::NoVideo);
        let reason: &'static str = if !has_video {
            "no_video"
        } else if power.display_off {
            "display_off"
        } else if power.session_locked {
            "session_locked"
        } else if power.system_suspended {
            "suspended"
        } else if power.remote_session {
            "remote_session"
        } else if self.config.manual_paused {
            "manual_pause"
        } else if occ.force_hibernate {
            "force_hibernate_app"
        } else if occ.any_fullscreen {
            "fullscreen_app"
        } else if occ.occluded {
            "occluded"
        } else if power.battery_saver && self.config.pause_on_battery_saver {
            "battery_saver"
        } else if power.on_battery {
            "on_battery"
        } else {
            "desktop_visible"
        };
        if is_dormant {
            if let Some(ref slot) = self.slot {
                slot.player.set_state(desired, fps_cap);
            }
            if self.gpu.is_some() || self.slot.is_some() {
                self.record_flight(playback_state_tag(desired), reason, false);
                // Fast 1.2s teardown for fullscreen games / blacklisted apps / lock / display-off,
                // 2.5s when exceeding the 256 MB footprint budget, or 30s warm retention under 256 MB
                // so frequent desktop switches remain instantaneous without cold GPU rebuilds.
                let urgent = occ.any_fullscreen
                    || occ.force_hibernate
                    || power.display_off
                    || power.session_locked
                    || power.system_suspended;
                let footprint_mb = current_working_set_mb()
                    + self.gpu.as_ref().map(|g| g.current_vram_mb()).unwrap_or(0.0);
                let delay_ms = crate::player::choose_deep_sleep_delay_ms(urgent, footprint_mb);
                self.arm_deep_sleep_timer(delay_ms);
            }
        } else {
            self.disarm_deep_sleep_timer();
            if self.gpu.is_none() || self.slot.is_none() {
                let _ = self.wake_from_deep_sleep(desired, fps_cap);
            } else if let Some(ref slot) = self.slot {
                slot.player.set_state(desired, fps_cap);
                self.record_flight(playback_state_tag(desired), reason, false);
            }
        }

        // Keep the coalesced 2s geometry guard armed ONLY while the desktop session is live and
        // eligible to transition via keyboard-only F11 / Win+Up / Win+Down; completely disarmed
        // (0 timers) during lock-screen, display-off, sleep, RDP, manual pause, or battery pause.
        let guard_needed = self.occlusion_guard_needed();
        self.sync_active_fs_guard(guard_needed);
        self.sync_screensaver_idle_timer();
        self.sync_effective_eco_qos();

        let deadline = hibernate_deadline(&self.config, desired, self.occluded_since);
        self.sync_hibernate_timer(deadline);
    }

    pub(super) fn apply_config(&mut self, mut new_cfg: AppConfig) {
        let gpu_pref_changed = self.config.prefer_igpu != new_cfg.prefer_igpu;
        let eco_changed = self.config.eco_qos != new_cfg.eco_qos;
        let group_changed = self.config.groups != new_cfg.groups
            || self.config.active_group != new_cfg.active_group
            || self.config.playlist_order != new_cfg.playlist_order;
        let was_sync = self.config.sync_static_wallpaper;
        if new_cfg.original_static_wallpaper.is_empty()
            && !self.config.original_static_wallpaper.is_empty()
        {
            new_cfg.original_static_wallpaper = self.config.original_static_wallpaper.clone();
            new_cfg.original_static_position = self.config.original_static_position;
        }
        self.config = new_cfg;
        if group_changed {
            self.playlist_scheduler.reset();
        }

        if was_sync && !self.config.sync_static_wallpaper {
            self.last_static_synced.clear();
            restore_original_wallpaper(
                &self.config.original_static_wallpaper,
                self.config.original_static_position,
            );
        }

        if eco_changed {
            self.sync_effective_eco_qos();
        }
        self.sync_hotkeys();
        self.sync_playlist_timer();
        self.sync_screensaver_idle_timer();

        if gpu_pref_changed && self.gpu.is_some() {
            self.recover_gpu_and_hosts();
            return;
        }

        let first_frame = self.maybe_sync_static_wallpaper();
        if let Some(ref slot) = self.slot {
            slot.player.update_config(
                self.config.video_path.clone(),
                self.config.scale_mode,
                self.config.active_cover_offset_x(),
                self.config.active_cover_offset_y(),
                self.config.dim_percent,
                self.config.fps_cap,
                self.config.speed_percent,
                self.config.playback_mode,
                slot.desc.width() as u32,
                slot.desc.height() as u32,
                first_frame,
            );
        }
        self.evaluate_primary_monitor();
        self.refresh_telemetry();
    }

    pub(super) fn rebuild_hosts(&mut self) {
        self.finish_exit_screensaver();
        self.screensaver_active = false;
        self.slot = None;
        let first_frame = self.maybe_sync_static_wallpaper();
        if let Some(ref gpu) = self.gpu {
            let init_state = if self.config.manual_paused {
                PlaybackState::Paused
            } else {
                PlaybackState::Active
            };
            let (topology, slot) = build_primary_slot(
                gpu, &self.config, self.ctrl_hwnd, init_state, self.config.fps_cap, first_frame,
            );
            self.topology = topology;
            if let Some(ref s) = slot {
                self.last_primary_desc = Some(s.desc.clone());
            }
            self.slot = slot;
        }
        self.evaluate_primary_monitor();
        self.refresh_telemetry();
    }

    /// Schedules a two-stage display geometry sync (250ms fast + 850ms Progman-settle pass)
    /// so resolution, DPI scale, rotation, or taskbar changes adapt seamlessly without flicker.
    pub(super) fn schedule_display_sync(&self) {
        unsafe {
            let _ = SetTimer(self.ctrl_hwnd, TIMER_DISPLAY_SYNC, 250, None);
            let _ = SetTimer(self.ctrl_hwnd, TIMER_DISPLAY_SETTLE, 850, None);
        }
    }

    /// Adapts primary wallpaper host & GPU swapchain IN-PLACE when resolution, DPI, or rotation
    /// changes on the same primary display (zero decoder restart!). If the primary display switched
    /// to a different physical monitor (e.g. external 4K monitor wired to dGPU), re-binds display-affinity GPU!
    pub(super) fn sync_display_geometry(&mut self) {
        let anchor = probe_desktop_anchor();
        let Some(new_desc) = primary_monitor() else {
            return;
        };
        let Some(ref gpu) = self.gpu else {
            // Currently in Zero-VRAM Deep Sleep: update cached descriptor without waking GPU!
            self.last_primary_desc = Some(new_desc);
            self.topology = anchor.topology;
            self.evaluate_primary_monitor();
            self.refresh_telemetry();
            return;
        };
        gpu.refresh_hdr_status(Some(new_desc.rect));

        let same_topology = anchor.topology == self.topology;
        let same_primary_device = self
            .slot
            .as_ref()
            .is_some_and(|s| s.desc.device_name.eq_ignore_ascii_case(&new_desc.device_name));

        if !same_primary_device {
            self.last_gpu_recovery = None;
            self.recover_gpu_and_hosts();
            return;
        }

        if !same_topology {
            self.rebuild_hosts();
            return;
        }

        let mut geom_changed = false;
        if let Some(ref mut slot) = self.slot {
            geom_changed = slot.desc.rect.left != new_desc.rect.left
                || slot.desc.rect.top != new_desc.rect.top
                || slot.desc.rect.right != new_desc.rect.right
                || slot.desc.rect.bottom != new_desc.rect.bottom
                || slot.desc.work_rect.left != new_desc.work_rect.left
                || slot.desc.work_rect.top != new_desc.work_rect.top
                || slot.desc.work_rect.right != new_desc.work_rect.right
                || slot.desc.work_rect.bottom != new_desc.work_rect.bottom
                || slot.desc.dpi != new_desc.dpi;

            slot.host.reposition(&anchor, &new_desc);
            slot.desc = new_desc.clone();
            self.last_primary_desc = Some(new_desc);
            slot.player.update_config(
                self.config.video_path.clone(),
                self.config.scale_mode,
                self.config.active_cover_offset_x(),
                self.config.active_cover_offset_y(),
                self.config.dim_percent,
                self.config.fps_cap,
                self.config.speed_percent,
                self.config.playback_mode,
                slot.desc.width() as u32,
                slot.desc.height() as u32,
                None,
            );
        }

        if geom_changed {
            drop(self.maybe_sync_static_wallpaper());
        }
        self.evaluate_primary_monitor();
        self.refresh_telemetry();
    }

    pub(super) fn schedule_wake_heal(&self) {
        unsafe {
            let _ = SetTimer(self.ctrl_hwnd, TIMER_WAKE_HEAL_FAST, 350, None);
            let _ = SetTimer(self.ctrl_hwnd, TIMER_WAKE_HEAL_SETTLE, 1500, None);
        }
    }

    pub(super) fn verify_and_heal_hosts(&mut self) {
        if let Some(ref gpu) = self.gpu {
            if gpu.is_device_lost() {
                self.recover_gpu_and_hosts();
                return;
            }
        } else {
            // In Zero-VRAM Deep Sleep: evaluate whether desktop is visible now (wakes automatically if so).
            self.evaluate_primary_monitor();
            self.refresh_telemetry();
            return;
        }

        let anchor = probe_desktop_anchor();
        let Some(new_desc) = primary_monitor() else {
            return;
        };
        if let Some(ref gpu) = self.gpu {
            gpu.refresh_hdr_status(Some(new_desc.rect));
        }

        let same_topology = anchor.topology == self.topology;
        let same_primary_device = self
            .slot
            .as_ref()
            .is_some_and(|s| s.desc.device_name.eq_ignore_ascii_case(&new_desc.device_name));

        if !same_primary_device {
            self.last_gpu_recovery = None;
            self.recover_gpu_and_hosts();
            return;
        }

        if !same_topology {
            self.rebuild_hosts();
            return;
        }

        let mut repaired = false;
        let mut geom_changed = false;
        if let Some(ref mut slot) = self.slot {
            match slot.host.verify_and_repair(&anchor, &new_desc) {
                HostHealth::NeedsRebuild => {
                    self.rebuild_hosts();
                    return;
                }
                HostHealth::RepairedInPlace => {
                    repaired = true;
                }
                HostHealth::Healthy => {}
            }

            geom_changed = slot.desc.rect.left != new_desc.rect.left
                || slot.desc.rect.top != new_desc.rect.top
                || slot.desc.rect.right != new_desc.rect.right
                || slot.desc.rect.bottom != new_desc.rect.bottom
                || slot.desc.work_rect.left != new_desc.work_rect.left
                || slot.desc.work_rect.top != new_desc.work_rect.top
                || slot.desc.work_rect.right != new_desc.work_rect.right
                || slot.desc.work_rect.bottom != new_desc.work_rect.bottom
                || slot.desc.dpi != new_desc.dpi;
            if geom_changed {
                slot.desc = new_desc.clone();
                self.last_primary_desc = Some(new_desc);
                slot.player.update_config(
                    self.config.video_path.clone(),
                    self.config.scale_mode,
                    self.config.active_cover_offset_x(),
                    self.config.active_cover_offset_y(),
                    self.config.dim_percent,
                    self.config.fps_cap,
                    self.config.speed_percent,
                    self.config.playback_mode,
                    slot.desc.width() as u32,
                    slot.desc.height() as u32,
                    None,
                );
            }
        }

        if geom_changed {
            drop(self.maybe_sync_static_wallpaper());
        }
        self.evaluate_primary_monitor();
        if repaired || geom_changed {
            self.refresh_telemetry();
        }
    }

    pub(super) fn recover_gpu_and_hosts(&mut self) {
        let now = Instant::now();
        if let Some(prev) = self.last_gpu_recovery {
            if now.duration_since(prev) < std::time::Duration::from_millis(800) {
                return;
            }
        }
        self.last_gpu_recovery = Some(now);
        self.finish_exit_screensaver();
        self.screensaver_active = false;
        self.disarm_deep_sleep_timer();
        self.slot = None;
        self.gpu = None;

        if !self.ensure_mf_started() {
            unsafe {
                let _ = SetTimer(self.ctrl_hwnd, TIMER_GPU_RETRY, 1500, None);
            }
            return;
        }

        let primary_rc = primary_monitor().map(|m| m.rect);
        match GpuContext::new_for_display(self.config.prefer_igpu, primary_rc) {
            Ok(new_gpu) => {
                self.last_adapter_name = new_gpu.adapter_name.clone();
                self.last_is_low_power_gpu = new_gpu.is_low_power_gpu;
                let gpu_arc = Arc::new(new_gpu);
                let init_state = if self.config.manual_paused {
                    PlaybackState::Paused
                } else {
                    PlaybackState::Active
                };
                self.gpu = Some(Arc::clone(&gpu_arc));
                let first_frame = self.maybe_sync_static_wallpaper();
                let (topology, slot) = build_primary_slot(
                    &gpu_arc,
                    &self.config,
                    self.ctrl_hwnd,
                    init_state,
                    self.config.fps_cap,
                    first_frame,
                );
                self.topology = topology;
                if let Some(ref s) = slot {
                    self.last_primary_desc = Some(s.desc.clone());
                }
                self.slot = slot;
                self.evaluate_primary_monitor();
                self.refresh_telemetry();
            }
            Err(_) => {
                unsafe {
                    let _ = SetTimer(self.ctrl_hwnd, TIMER_GPU_RETRY, 1500, None);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::occlusion::OcclusionResult;

    #[test]
    fn occlusion_deadline_survives_guard_checks_and_tracks_policy_changes() {
        let mut config = AppConfig {
            hibernate_delay_secs: 15,
            ..Default::default()
        };
        let start = Instant::now();
        let occluded = OcclusionResult {
            occluded: true,
            any_fullscreen: false,
            force_hibernate: false,
        };
        for elapsed in [0, 2, 14, 15] {
            let (desired, _) = evaluate_eco_state(
                &config,
                true,
                Default::default(),
                occluded,
                Some(start),
                start + Duration::from_secs(elapsed),
            );
            let expected = (elapsed < 15).then_some(start + Duration::from_secs(15));
            assert_eq!(hibernate_deadline(&config, desired, Some(start)), expected);
        }

        let paused = PlaybackState::Paused;
        config.hibernate_delay_secs = 30;
        assert_eq!(
            hibernate_deadline(&config, paused, Some(start)),
            Some(start + Duration::from_secs(30))
        );
        assert_eq!(hibernate_deadline(&config, paused, None), None);
        config.manual_paused = true;
        assert_eq!(hibernate_deadline(&config, paused, Some(start)), None);
        config.manual_paused = false;
        config.hibernate_delay_secs = 0;
        assert_eq!(hibernate_deadline(&config, paused, Some(start)), None);
    }
}
