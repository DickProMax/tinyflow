pub mod occlusion;
pub mod power;

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    PostMessageW, EVENT_OBJECT_CLOAKED, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE,
    EVENT_OBJECT_UNCLOAKED, EVENT_SYSTEM_CAPTUREEND, EVENT_SYSTEM_FOREGROUND,
    EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MOVESIZEEND,
    EVENT_SYSTEM_SWITCHEND, OBJID_WINDOW, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP,
};

use crate::config::{AppConfig, BatteryPolicy};
use crate::player::PlaybackState;
use occlusion::OcclusionResult;
use power::PowerSessionState;

pub const WM_OCCLUSION_DIRTY: u32 = WM_APP + 25;

static HOOK_TARGET_HWND: AtomicIsize = AtomicIsize::new(0);
static OCCLUSION_DIRTY_QUEUED: AtomicBool = AtomicBool::new(false);

/// Resets the WinEvent coalescing flag once the daemon has dequeued `WM_OCCLUSION_DIRTY`.
pub fn acknowledge_occlusion_dirty() {
    OCCLUSION_DIRTY_QUEUED.store(false, Ordering::Release);
}

/// Event-driven WinEvent hook set (zero background polling).
pub struct WinEventWatcher {
    hooks: Vec<HWINEVENTHOOK>,
}

impl WinEventWatcher {
    pub fn install(target_hwnd: HWND) -> Self {
        HOOK_TARGET_HWND.store(target_hwnd.0 as isize, Ordering::SeqCst);
        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        // Zero-noise event-driven hook set: deliberately omits `EVENT_OBJECT_LOCATIONCHANGE`
        // (which fires hundreds of cross-process IPC wakeups/sec during web scrolling, tooltips,
        // and animations), replacing it with `SWITCHEND` + `CAPTUREEND` (title-bar maximize/restore)
        // plus an active-only lightweight guard for keyboard-only `F11` / `Win+Up` transitions!
        let ranges = [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_SYSTEM_CAPTUREEND, EVENT_SYSTEM_CAPTUREEND),
            (EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZEEND),
            (EVENT_SYSTEM_SWITCHEND, EVENT_SYSTEM_SWITCHEND),
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
            (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
        ];

        let mut hooks = Vec::with_capacity(ranges.len());
        unsafe {
            for (min_ev, max_ev) in ranges {
                let h = SetWinEventHook(min_ev, max_ev, None, Some(win_event_proc), 0, 0, flags);
                if !h.is_invalid() {
                    hooks.push(h);
                }
            }
        }
        Self { hooks }
    }
}

impl Drop for WinEventWatcher {
    fn drop(&mut self) {
        HOOK_TARGET_HWND.store(0, Ordering::SeqCst);
        unsafe {
            for h in self.hooks.drain(..) {
                let _ = UnhookWinEvent(h);
            }
        }
    }
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _id_event_thread: u32,
    _event_time: u32,
) {
    // Only react to top-level window object events (ignore child widget noise).
    if event >= EVENT_OBJECT_DESTROY
        && (id_object != OBJID_WINDOW.0 || id_child != 0 || hwnd.0.is_null())
    {
        return;
    }
    let target = HOOK_TARGET_HWND.load(Ordering::Relaxed);
    if target != 0
        && OCCLUSION_DIRTY_QUEUED
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        && PostMessageW(
            HWND(target as *mut _),
            WM_OCCLUSION_DIRTY,
            WPARAM(0),
            LPARAM(0),
        )
        .is_err()
    {
        OCCLUSION_DIRTY_QUEUED.store(false, Ordering::Release);
    }
}

/// Evaluates the 4-stage eco state machine for a single monitor.
/// Returns `(desired_state, target_fps_cap)`.
pub fn evaluate_eco_state(
    config: &AppConfig,
    has_video: bool,
    power: PowerSessionState,
    occ: OcclusionResult,
    occluded_since: Option<Instant>,
    now: Instant,
) -> (PlaybackState, u32) {
    if !has_video {
        return (PlaybackState::NoVideo, 0);
    }

    // Deepest power-saving triggers -> immediate Hibernate (0% CPU/GPU, ~0 MB VRAM).
    if power.display_off || power.session_locked || power.remote_session || power.system_suspended {
        return (PlaybackState::Hibernated, 0);
    }
    if occ.force_hibernate {
        return (PlaybackState::Hibernated, 0);
    }
    if occ.any_fullscreen && config.hibernate_on_fullscreen {
        return (PlaybackState::Hibernated, 0);
    }
    if power.battery_saver && config.pause_on_battery_saver {
        return (PlaybackState::Hibernated, 0);
    }
    if power.on_battery && config.battery_policy == BatteryPolicy::Pause {
        return (PlaybackState::Hibernated, 0);
    }

    if config.manual_paused {
        return (PlaybackState::Paused, 0);
    }

    if occ.occluded {
        if config.hibernate_delay_secs > 0 {
            if let Some(since) = occluded_since {
                if now.duration_since(since) >= Duration::from_secs(config.hibernate_delay_secs as u64)
                {
                    return (PlaybackState::Hibernated, 0);
                }
            }
        }
        return (PlaybackState::Paused, 0);
    }

    // Desktop is visible: apply explicit battery FPS policy (same choices as AC: 24/30/60/Native).
    if power.on_battery {
        match config.battery_policy {
            BatteryPolicy::Pause => return (PlaybackState::Hibernated, 0),
            BatteryPolicy::Fps24 => return (PlaybackState::EcoThrottled, 24),
            BatteryPolicy::Fps30 => return (PlaybackState::EcoThrottled, 30),
            BatteryPolicy::Fps60 => return (PlaybackState::EcoThrottled, 60),
            BatteryPolicy::Native => return (PlaybackState::Active, 0),
        }
    }

    (PlaybackState::Active, config.fps_cap)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fullscreen_triggers_immediate_hibernate() {
        let cfg = AppConfig::default();
        let (st, fps) = evaluate_eco_state(
            &cfg,
            true,
            PowerSessionState::default(),
            OcclusionResult {
                occluded: true,
                any_fullscreen: true,
                force_hibernate: false,
            },
            None,
            Instant::now(),
        );
        assert_eq!(st, PlaybackState::Hibernated);
        assert_eq!(fps, 0);
    }

    #[test]
    fn blacklist_app_triggers_immediate_hibernate() {
        let cfg = AppConfig::default();
        let (st, _) = evaluate_eco_state(
            &cfg,
            true,
            PowerSessionState::default(),
            OcclusionResult {
                occluded: true,
                any_fullscreen: false,
                force_hibernate: true,
            },
            None,
            Instant::now(),
        );
        assert_eq!(st, PlaybackState::Hibernated);
    }

    #[test]
    fn occlusion_transitions_pause_then_hibernate() {
        let cfg = AppConfig {
            hibernate_delay_secs: 15,
            ..Default::default()
        };
        let t0 = Instant::now();
        let occ = OcclusionResult {
            occluded: true,
            any_fullscreen: false,
            force_hibernate: false,
        };
        let (st1, _) = evaluate_eco_state(
            &cfg,
            true,
            PowerSessionState::default(),
            occ,
            Some(t0),
            t0 + Duration::from_secs(5),
        );
        assert_eq!(st1, PlaybackState::Paused);

        let (st2, _) = evaluate_eco_state(
            &cfg,
            true,
            PowerSessionState::default(),
            occ,
            Some(t0),
            t0 + Duration::from_secs(16),
        );
        assert_eq!(st2, PlaybackState::Hibernated);
    }

    #[test]
    fn battery_throttles_fps() {
        let mut cfg = AppConfig::default();
        assert_eq!(cfg.battery_policy, BatteryPolicy::Fps60);
        let on_bat = PowerSessionState {
            on_battery: true,
            ..Default::default()
        };
        let visible = OcclusionResult {
            occluded: false,
            any_fullscreen: false,
            force_hibernate: false,
        };
        let now = Instant::now();

        assert_eq!(
            evaluate_eco_state(&cfg, true, on_bat, visible, None, now),
            (PlaybackState::EcoThrottled, 60)
        );
        cfg.battery_policy = BatteryPolicy::Fps30;
        assert_eq!(
            evaluate_eco_state(&cfg, true, on_bat, visible, None, now),
            (PlaybackState::EcoThrottled, 30)
        );
        cfg.battery_policy = BatteryPolicy::Fps24;
        assert_eq!(
            evaluate_eco_state(&cfg, true, on_bat, visible, None, now),
            (PlaybackState::EcoThrottled, 24)
        );
        cfg.battery_policy = BatteryPolicy::Native;
        assert_eq!(
            evaluate_eco_state(&cfg, true, on_bat, visible, None, now),
            (PlaybackState::Active, 0)
        );
        cfg.battery_policy = BatteryPolicy::Pause;
        assert_eq!(
            evaluate_eco_state(&cfg, true, on_bat, visible, None, now),
            (PlaybackState::Hibernated, 0)
        );
    }
}
