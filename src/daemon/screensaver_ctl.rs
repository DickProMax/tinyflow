use std::ffi::c_void;

use windows::core::{GUID, HRESULT};
use windows::Win32::System::Com::CLSCTX_ALL;

use super::*;

#[link(name = "kernel32")]
extern "system" {
    fn GetTickCount() -> u32;
}

#[link(name = "ole32")]
extern "system" {
    fn CoCreateInstance(
        rclsid: *const GUID,
        punkouter: *mut c_void,
        dwclscontext: u32,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT;
}

const CLSID_MM_DEVICE_ENUMERATOR: GUID = GUID::from_u128(0xbcde0395_e52f_467c_8e3d_c4579291692e);
const IID_IMM_DEVICE_ENUMERATOR: GUID = GUID::from_u128(0xa95664d2_9614_4f35_a746_de8db63617e6);
const IID_IAUDIO_METER_INFORMATION: GUID = GUID::from_u128(0xc02216f6_8c67_4b5b_9d00_d008e73e0064);

#[repr(C)]
struct ComObject {
    vtbl: *const *const c_void,
}

unsafe fn com_release(obj: *mut ComObject) {
    if !obj.is_null() {
        let release: unsafe extern "system" fn(*mut c_void) -> u32 =
            std::mem::transmute(*(*obj).vtbl.add(2));
        release(obj as *mut c_void);
    }
}

/// Zero-dependency WASAPI peak-meter probe (`IMMDeviceEnumerator` -> `IAudioMeterInformation::GetPeakValue`).
/// Only invoked once the idle threshold has already elapsed (zero polling during normal use) so
/// watching videos, listening to music, or attending calls never triggers the idle screensaver.
pub(crate) fn is_system_audio_playing() -> bool {
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let playing = (|| -> bool {
            let mut enum_raw: *mut c_void = std::ptr::null_mut();
            let hr = CoCreateInstance(
                &CLSID_MM_DEVICE_ENUMERATOR,
                std::ptr::null_mut(),
                CLSCTX_ALL.0,
                &IID_IMM_DEVICE_ENUMERATOR,
                &mut enum_raw,
            );
            if hr.is_err() || enum_raw.is_null() {
                return false;
            }
            let enumerator = enum_raw as *mut ComObject;
            // IMMDeviceEnumerator::GetDefaultAudioEndpoint (vtable slot 4)
            let get_default: unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> HRESULT =
                std::mem::transmute(*(*enumerator).vtbl.add(4));

            let mut any_peak = false;
            // Probe eMultimedia (1) and eConsole (0) render endpoints (eRender = 0).
            for role in [1u32, 0u32] {
                let mut dev_raw: *mut c_void = std::ptr::null_mut();
                if get_default(enum_raw, 0, role, &mut dev_raw).is_ok() && !dev_raw.is_null() {
                    let device = dev_raw as *mut ComObject;
                    // IMMDevice::Activate (vtable slot 3)
                    let activate: unsafe extern "system" fn(
                        *mut c_void,
                        *const GUID,
                        u32,
                        *const c_void,
                        *mut *mut c_void,
                    ) -> HRESULT = std::mem::transmute(*(*device).vtbl.add(3));
                    let mut meter_raw: *mut c_void = std::ptr::null_mut();
                    if activate(
                        dev_raw,
                        &IID_IAUDIO_METER_INFORMATION,
                        CLSCTX_ALL.0,
                        std::ptr::null(),
                        &mut meter_raw,
                    )
                    .is_ok()
                        && !meter_raw.is_null()
                    {
                        let meter = meter_raw as *mut ComObject;
                        // IAudioMeterInformation::GetPeakValue (vtable slot 3)
                        let get_peak: unsafe extern "system" fn(*mut c_void, *mut f32) -> HRESULT =
                            std::mem::transmute(*(*meter).vtbl.add(3));
                        let mut peak = 0.0f32;
                        if get_peak(meter_raw, &mut peak).is_ok() && peak > 0.001 {
                            any_peak = true;
                        }
                        com_release(meter);
                    }
                    com_release(device);
                }
                if any_peak {
                    break;
                }
            }
            com_release(enumerator);
            any_peak
        })();
        if com_ok {
            CoUninitialize();
        }
        playing
    }
}

impl DaemonState {
    pub(super) fn screensaver_hwnd(&self) -> HWND {
        self.screensaver
            .as_ref()
            .map(|s| s.hwnd)
            .unwrap_or_default()
    }

    pub(super) fn sync_screensaver_idle_timer(&mut self) {
        let threshold = self.config.screensaver_idle_secs;
        if threshold == 0 || self.screensaver_active || !self.occlusion_guard_needed() {
            self.disarm_screensaver_idle_timer();
        } else if self.screensaver_idle_timer_secs != Some(threshold) {
            // A settings change can shorten a running timer. Routine occlusion checks
            // must leave its deadline alone, including while audio blocks activation.
            self.disarm_screensaver_idle_timer();
            let delay = next_idle_check_ms(query_user_idle_ms(), threshold);
            let armed = unsafe {
                SetCoalescableTimer(self.ctrl_hwnd, TIMER_SCREENSAVER_IDLE, delay, None, 500) != 0
                    || SetTimer(self.ctrl_hwnd, TIMER_SCREENSAVER_IDLE, delay, None) != 0
            };
            self.screensaver_idle_timer_secs = armed.then_some(threshold);
        }
    }

    fn disarm_screensaver_idle_timer(&mut self) {
        if self.screensaver_idle_timer_secs.take().is_some() {
            unsafe {
                let _ = KillTimer(self.ctrl_hwnd, TIMER_SCREENSAVER_IDLE);
            }
        }
    }

    pub(super) fn start_screensaver(&mut self) {
        if self.screensaver_active || self.config.video_path.is_empty() {
            return;
        }
        let power = self.power_watcher.state;
        let Some((state, fps_cap)) = visible_playback(&self.config, power) else {
            return;
        };
        unsafe {
            let _ = KillTimer(self.ctrl_hwnd, TIMER_SS_FADE_DONE);
        }
        self.screensaver = None;
        self.disarm_deep_sleep_timer();
        if (self.gpu.is_none() || self.slot.is_none())
            && !self.wake_from_deep_sleep(state, fps_cap)
        {
            return;
        }
        let Some(ref slot) = self.slot else {
            return;
        };
        let desc = slot.desc.clone();
        if let Ok(ss) = ScreensaverWindow::create(&desc, self.ctrl_hwnd, WM_SS_DISMISS) {
            slot.player
                .set_screensaver_hwnd(Some(ss.hwnd), self.config.screensaver_show_clock);
            slot.player.set_state(state, fps_cap);
            self.screensaver = Some(ss);
            self.screensaver_active = true;
            self.disarm_screensaver_idle_timer();
            self.record_flight(playback_state_tag(state), "screensaver_start", true);
            self.refresh_telemetry();
        }
    }

    pub(super) fn exit_screensaver(&mut self) {
        if !self.screensaver_active && self.screensaver.is_none() {
            return;
        }
        self.screensaver_active = false;
        self.screensaver_cooldown_until = Some(Instant::now() + Duration::from_secs(3));
        if let Some(ref ss) = self.screensaver {
            ss.begin_click_through_exit();
        }
        if let Some(ref slot) = self.slot {
            slot.player.begin_screensaver_fade_out();
        }
        unsafe {
            let _ = SetTimer(self.ctrl_hwnd, TIMER_SS_FADE_DONE, 340, None);
        }
        self.evaluate_primary_monitor();
        self.refresh_telemetry();
    }

    pub(super) fn finish_exit_screensaver(&mut self) {
        unsafe {
            let _ = KillTimer(self.ctrl_hwnd, TIMER_SS_FADE_DONE);
        }
        let had_ss = self.screensaver.is_some();
        if let Some(ref slot) = self.slot {
            slot.player.set_screensaver_hwnd(None, false);
        }
        self.screensaver = None;
        if had_ss {
            self.record_flight("Active", "screensaver_end", true);
        }
    }

    pub(super) fn check_idle_screensaver(&mut self) {
        if self.screensaver_idle_timer_secs.is_none() {
            return;
        }
        self.disarm_screensaver_idle_timer();
        let power = self.power_watcher.state;
        let battery_blocked = (power.battery_saver && self.config.pause_on_battery_saver)
            || (power.on_battery && self.config.battery_policy == BatteryPolicy::Pause);
        let ready = should_trigger_idle_screensaver(
            query_user_idle_ms(),
            self.config.screensaver_idle_secs,
            !self.config.video_path.is_empty(),
            self.config.manual_paused,
            power.display_off
                || power.session_locked
                || power.system_suspended
                || power.remote_session,
            battery_blocked,
        );
        if !ready
            || self.screensaver_active
            || self
                .screensaver_cooldown_until
                .is_some_and(|until| Instant::now() < until)
        {
            self.sync_screensaver_idle_timer();
            return;
        }

        let blocked_by_app = self
            .slot
            .as_ref()
            .map(|s| s.desc.clone())
            .or_else(|| self.last_primary_desc.clone())
            .or_else(primary_monitor)
            .is_some_and(|desc| {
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
                    &desc,
                    self.config.occlusion_mode,
                    &ignore,
                    &rules,
                );
                occ.any_fullscreen || occ.force_hibernate
            });

        if !blocked_by_app && !is_system_audio_playing() {
            self.start_screensaver();
        }
        self.sync_screensaver_idle_timer();
    }
}

// Further input can only postpone the deadline. Recheck on expiry, then retain
// the two-second retry interval for fullscreen, audio, and cooldown blockers.
fn next_idle_check_ms(idle_ms: u64, threshold_secs: u32) -> u32 {
    let remaining = (u64::from(threshold_secs) * 1_000).saturating_sub(idle_ms);
    if remaining == 0 {
        2_000
    } else {
        remaining.min(u64::from(u32::MAX)) as u32
    }
}

fn query_user_idle_ms() -> u64 {
    let mut lii = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    unsafe {
        if GetLastInputInfo(&mut lii).as_bool() {
            GetTickCount().wrapping_sub(lii.dwTime) as u64
        } else {
            0
        }
    }
}

pub(crate) fn should_trigger_idle_screensaver(
    idle_ms: u64,
    threshold_secs: u32,
    has_video: bool,
    manual_paused: bool,
    session_blocked: bool,
    battery_blocked: bool,
) -> bool {
    if threshold_secs == 0 || !has_video || manual_paused || session_blocked || battery_blocked {
        return false;
    }
    let threshold_ms = (threshold_secs as u64).saturating_mul(1_000);
    idle_ms >= threshold_ms
}

#[cfg(test)]
mod tests {
    use super::next_idle_check_ms;

    #[test]
    fn idle_timer_tracks_remaining_time_then_rechecks_blockers() {
        assert_eq!(next_idle_check_ms(0, 300), 300_000);
        assert_eq!(next_idle_check_ms(265_000, 300), 35_000);
        assert_eq!(next_idle_check_ms(299_999, 300), 1);
        assert_eq!(next_idle_check_ms(300_000, 300), 2_000);
        assert_eq!(next_idle_check_ms(305_000, 300), 2_000);
    }
}
