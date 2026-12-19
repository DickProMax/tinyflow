use super::*;

/// Modal Win32 actions (`TrackPopupMenu`, `IFileOpenDialog::Show`) MUST run outside `DAEMON`'s
/// `RefCell` borrow because their nested message loops synchronously dispatch `WM_ENTERMENULOOP`,
/// `WM_INITMENUPOPUP`, `WM_TIMER`, `WM_IPC_WAKE`, etc. back into `ctrl_wnd_proc`.
enum DeferredDaemonTask {
    ShowTrayMenu {
        hwnd: HWND,
        lang: crate::i18n::Lang,
        ui_theme: crate::config::UiThemeStyle,
        custom_theme: crate::config::CustomThemeSpec,
        is_paused: bool,
        library: Vec<String>,
        active_video: String,
    },
    PickVideo {
        hwnd: HWND,
        lang: crate::i18n::Lang,
    },
}

fn run_deferred_daemon_task(task: DeferredDaemonTask) {
    match task {
        DeferredDaemonTask::ShowTrayMenu {
            hwnd,
            lang,
            ui_theme,
            custom_theme,
            is_paused,
            library,
            active_video,
        } => {
            crate::ui::tray_menu::show_themed_tray_menu(
                hwnd,
                lang,
                ui_theme,
                custom_theme,
                is_paused,
                &library,
                &active_video,
            );
        }
        DeferredDaemonTask::PickVideo { hwnd, lang } => {
            let already_open = DAEMON_PICKER_OPEN.with(|flag| {
                if flag.get() {
                    true
                } else {
                    flag.set(true);
                    false
                }
            });
            if already_open {
                return;
            }
            struct PickerResetGuard;
            impl Drop for PickerResetGuard {
                fn drop(&mut self) {
                    DAEMON_PICKER_OPEN.with(|flag| flag.set(false));
                }
            }
            let _guard = PickerResetGuard;

            if let Some(path) = pick_video_file(hwnd, lang) {
                if !config::is_mp4_file(std::path::Path::new(&path)) {
                    let settings = DAEMON.with(|cell| {
                        let state = cell.try_borrow().ok()?;
                        let state = state.as_ref()?;
                        let cfg = &state.config;
                        let jobs = crate::player::transcode::TranscodeOptions::for_batch(
                            cfg, vec![path], None,
                        );
                        Some((jobs, cfg.prefer_igpu, state.gpu.clone(), cfg.playback_selection()))
                    });
                    let Some((jobs, prefer_igpu, gpu, initial)) = settings else { return };
                    std::thread::spawn(move || {
                        let mut results = crate::player::transcode::import_videos(
                            &jobs, prefer_igpu, gpu, None,
                        );
                        if let Some(Ok(out)) = results.pop() {
                            let _ = AppConfig::update_on_disk(|cfg| {
                                cfg.finish_video_job(&[out], &initial, true);
                            });
                            let _ = crate::ipc::send_command("RELOAD");
                        }
                    });
                } else {
                    DAEMON.with(|cell| {
                        if let Ok(mut borrow) = cell.try_borrow_mut() {
                            if let Some(state) = borrow.as_mut() {
                                state.switch_global_video(path);
                            }
                        }
                    });
                }
            }
        }
    }
}

pub(super) unsafe extern "system" fn ctrl_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let (handled, deferred) = DAEMON.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            return (false, None);
        };
        let Some(state) = borrow.as_mut() else {
            return (false, None);
        };

        if msg == state.taskbar_created_msg && state.taskbar_created_msg != 0 {
            let lang = state.config.language.resolve();
            state.tray.re_add(lang);
            state.rebuild_hosts();
            // Explorer's Progman/SHELLDLL_DefView may finish initializing slightly after TaskbarCreated.
            let _ = SetTimer(hwnd, TIMER_WAKE_HEAL_SETTLE, 1200, None);
            return (true, None);
        }

        let mut deferred_task = None;
        let handled = match msg {
            WM_TRAY_ICON => {
                let ev = (lparam.0 & 0xFFFF) as u32;
                if ev == WM_RBUTTONUP {
                    let lang = state.config.language.resolve();
                    let active_video = state.config.video_path.clone();
                    deferred_task = Some(DeferredDaemonTask::ShowTrayMenu {
                        hwnd: state.ctrl_hwnd,
                        lang,
                        ui_theme: state.config.ui_theme,
                        custom_theme: state.config.custom_theme,
                        is_paused: state.config.manual_paused,
                        library: state.config.library.clone(),
                        active_video,
                    });
                } else if ev == WM_MBUTTONUP {
                    state.toggle_pause();
                } else if ev == WM_LBUTTONDBLCLK || ev == WM_LBUTTONUP {
                    state.flush_usage_time();
                    launch_settings_process();
                }
                true
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                if (CMD_RECENT_BASE..CMD_RECENT_BASE + CMD_RECENT_MAX).contains(&id) {
                    let idx = id - CMD_RECENT_BASE;
                    let families = state.config.wallpaper_families();
                    if let Some(fam) = families.get(idx) {
                        if let Some(path) = state.config.available_variant(fam.active_path.clone()) {
                            state.switch_global_video(path);
                        }
                    }
                    return (true, None);
                }
                match id {
                    CMD_OPEN_SETTINGS => {
                        state.flush_usage_time();
                        launch_settings_process();
                    }
                    CMD_PICK_VIDEO => {
                        deferred_task = Some(DeferredDaemonTask::PickVideo {
                            hwnd: state.ctrl_hwnd,
                            lang: state.config.language.resolve(),
                        });
                    }
                    CMD_NEXT_WALL => state.next_wallpaper(true),
                    CMD_SCREENSAVER => state.start_screensaver(),
                    CMD_TOGGLE_PAUSE => state.toggle_pause(),
                    CMD_REATTACH => state.rebuild_hosts(),
                    CMD_TRIM_VRAM => {
                        state.trim_gpu_safe();
                        state.refresh_telemetry();
                    }
                    CMD_QUIT => PostQuitMessage(0),
                    _ => {}
                }
                true
            }
            WM_HOTKEY => {
                match wparam.0 as i32 {
                    HOTKEY_PAUSE_ID => state.toggle_pause(),
                    HOTKEY_NEXT_ID => state.next_wallpaper(true),
                    _ => {}
                }
                true
            }
            WM_IPC_WAKE => {
                state.drain_ipc();
                true
            }
            WM_GPU_LOST => {
                state.recover_gpu_and_hosts();
                true
            }
            WM_VIDEO_EOF => {
                state.handle_video_eof();
                true
            }
            WM_SS_DISMISS => {
                state.exit_screensaver();
                true
            }
            WM_OCCLUSION_DIRTY => {
                acknowledge_occlusion_dirty();
                state.schedule_occlusion_eval();
                true
            }
            WM_SETTINGCHANGE => {
                // Only sync display geometry on taskbar work-area (SPI_SETWORKAREA = 0x002F)
                // or DPI override changes (0x009F). Ignore SPI_SETDESKWALLPAPER (0x0014) to
                // avoid self-triggered feedback loops when syncing frame 0 static wallpaper!
                const SPI_SETWORKAREA_ID: usize = 0x002F;
                const SPI_SETLOGICALDPIOVERRIDE_ID: usize = 0x009F;
                if wparam.0 == SPI_SETWORKAREA_ID || wparam.0 == SPI_SETLOGICALDPIOVERRIDE_ID {
                    state.schedule_display_sync();
                }
                true
            }
            WM_DPICHANGED | WM_DISPLAYCHANGE => {
                state.schedule_display_sync();
                true
            }
            WM_DWMCOMPOSITIONCHANGED => {
                state.schedule_wake_heal();
                true
            }
            WM_POWERBROADCAST | WM_WTSSESSION_CHANGE => {
                match state.power_watcher.handle_message(msg, wparam, lparam) {
                    PowerEvent::SystemSuspend => {
                        state.flush_usage_time();
                        state.usage_paused = true;
                        state.enter_deep_sleep();
                    }
                    PowerEvent::SystemResume => {
                        state.usage_checkpoint = Instant::now();
                        state.usage_paused = false;
                        // Two-stage wake heal: fast check at 900ms + dock/Explorer settle at 2200ms.
                        let _ = SetTimer(hwnd, TIMER_RESUME_HEAL, 900, None);
                        let _ = SetTimer(hwnd, TIMER_WAKE_HEAL_SETTLE, 2200, None);
                    }
                    PowerEvent::WakeHeal => {
                        // Lid opened, Modern Standby display turned on, or Windows Hello unlocked:
                        // immediately resume playback cleanly, then verify Z-order/GPU at 350ms & 1500ms.
                        state.evaluate_primary_monitor();
                        state.schedule_wake_heal();
                        state.refresh_telemetry();
                    }
                    PowerEvent::StateChanged => {
                        if state.power_watcher.state.display_off
                            || state.power_watcher.state.session_locked
                        {
                            state.enter_deep_sleep();
                        } else {
                            state.evaluate_primary_monitor();
                            state.refresh_telemetry();
                        }
                    }
                    PowerEvent::None => {}
                }
                true
            }
            WM_TIMER => {
                match wparam.0 {
                    TIMER_OCCLUSION_DEBOUNCE => {
                        let _ = KillTimer(hwnd, TIMER_OCCLUSION_DEBOUNCE);
                        state.debounce_armed = false;
                        state.evaluate_primary_monitor();
                        state.refresh_telemetry();
                    }
                    TIMER_HIBERNATE_CHECK if state.hibernate_deadline.is_some() => {
                        // Win32 timers repeat. Disarm before rechecking visibility so
                        // an early or stale notification can rearm the remaining delay.
                        state.sync_hibernate_timer(None);
                        state.evaluate_primary_monitor();
                        state.refresh_telemetry();
                    }
                    TIMER_DEEP_SLEEP => {
                        state.maybe_enter_deep_sleep();
                    }
                    TIMER_ACTIVE_FS_GUARD => {
                        state.evaluate_primary_monitor();
                    }
                    TIMER_SCREENSAVER_IDLE => {
                        state.check_idle_screensaver();
                    }
                    TIMER_SS_FADE_DONE => {
                        state.finish_exit_screensaver();
                    }
                    TIMER_BOOT_SETTLE => {
                        let lang = state.config.language.resolve();
                        let tray_ok = state.tray.ensure_added(lang);
                        state.verify_and_heal_hosts();
                        state.boot_settle_step = state.boot_settle_step.saturating_add(1);
                        let next_ms = match state.boot_settle_step {
                            1 => Some(3500),
                            2 => Some(7000),
                            3..=5 if !tray_ok => Some(10_000),
                            _ => None,
                        };
                        if let Some(ms) = next_ms {
                            let _ = SetTimer(hwnd, TIMER_BOOT_SETTLE, ms, None);
                        } else {
                            let _ = KillTimer(hwnd, TIMER_BOOT_SETTLE);
                        }
                    }
                    TIMER_RESUME_HEAL => {
                        let _ = KillTimer(hwnd, TIMER_RESUME_HEAL);
                        state.verify_and_heal_hosts();
                    }
                    TIMER_WAKE_HEAL_FAST => {
                        let _ = KillTimer(hwnd, TIMER_WAKE_HEAL_FAST);
                        state.verify_and_heal_hosts();
                    }
                    TIMER_WAKE_HEAL_SETTLE => {
                        let _ = KillTimer(hwnd, TIMER_WAKE_HEAL_SETTLE);
                        state.verify_and_heal_hosts();
                    }
                    TIMER_GPU_RETRY => {
                        let _ = KillTimer(hwnd, TIMER_GPU_RETRY);
                        state.last_gpu_recovery = None;
                        state.recover_gpu_and_hosts();
                    }
                    TIMER_DISPLAY_SYNC => {
                        let _ = KillTimer(hwnd, TIMER_DISPLAY_SYNC);
                        state.sync_display_geometry();
                    }
                    TIMER_DISPLAY_SETTLE => {
                        let _ = KillTimer(hwnd, TIMER_DISPLAY_SETTLE);
                        state.sync_display_geometry();
                    }
                    TIMER_PLAYLIST => {
                        if state.should_advance_scheduled_playlist() {
                            state.next_wallpaper(false);
                        }
                    }
                    TIMER_TELEMETRY => {
                        state.refresh_telemetry();
                        state.maybe_disarm_telemetry_timer();
                    }
                    _ => {}
                }
                true
            }
            WM_ENDSESSION => {
                if wparam.0 != 0 {
                    state.flush_usage_time();
                }
                false
            }
            WM_DESTROY => {
                state.flush_usage_time();
                PostQuitMessage(0);
                true
            }
            _ => false,
        };
        (handled, deferred_task)
    });

    if let Some(task) = deferred {
        run_deferred_daemon_task(task);
    }

    if handled {
        LRESULT(0)
    } else {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

