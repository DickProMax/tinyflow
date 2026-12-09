use windows::core::GUID;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Power::{
    GetSystemPowerStatus, RegisterPowerSettingNotification, UnregisterPowerSettingNotification,
    HPOWERNOTIFY, POWERBROADCAST_SETTING, SYSTEM_POWER_STATUS,
};
use windows::Win32::System::RemoteDesktop::{
    WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DEVICE_NOTIFY_WINDOW_HANDLE, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND,
    PBT_POWERSETTINGCHANGE, WM_POWERBROADCAST, WM_WTSSESSION_CHANGE, WTS_CONSOLE_CONNECT,
    WTS_CONSOLE_DISCONNECT, WTS_REMOTE_CONNECT, WTS_REMOTE_DISCONNECT, WTS_SESSION_LOCK,
    WTS_SESSION_UNLOCK,
};

// Standard Windows 11 Power & Modern Standby (S0ix) Setting GUIDs (winnt.h)
const GUID_ACDC_POWER_SOURCE: GUID = GUID::from_u128(0x5D3E9A59_E9D5_4B00_A6BD_FF34FF516548);
const GUID_POWER_SAVING_STATUS: GUID = GUID::from_u128(0xE00958C0_C213_4ACE_AC77_FECCED2EEEA5);
const GUID_CONSOLE_DISPLAY_STATE: GUID = GUID::from_u128(0x6FE69556_704A_47A0_8F24_C28D936FDA47);
const GUID_SESSION_DISPLAY_STATUS: GUID = GUID::from_u128(0x2B84C20E_AD23_4DDF_93DB_05FFBD7EFCA5);
const GUID_LIDSWITCH_STATE_CHANGE: GUID = GUID::from_u128(0xBA3E0F4D_B817_4094_A2D1_D56379E6A0F3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerEvent {
    None,
    StateChanged,
    /// Lid opened, Modern Standby display woke, or Windows Hello session unlocked ->
    /// run non-destructive Z-order/host/GPU verification + settle pass.
    WakeHeal,
    SystemSuspend,
    SystemResume,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PowerSessionState {
    pub on_battery: bool,
    pub battery_saver: bool,
    pub display_off: bool,
    pub lid_closed: bool,
    pub session_locked: bool,
    pub remote_session: bool,
    pub system_suspended: bool,
}

impl PowerSessionState {
    pub fn query_initial() -> Self {
        let mut st = Self::default();
        unsafe {
            let mut sps = SYSTEM_POWER_STATUS::default();
            if GetSystemPowerStatus(&mut sps).is_ok() {
                st.on_battery = sps.ACLineStatus == 0;
                st.battery_saver = sps.SystemStatusFlag != 0;
            }
        }
        st
    }

    /// Pure state machine for `PBT_POWERSETTINGCHANGE` (tested independently of Win32 HWND).
    pub fn apply_power_setting(&mut self, guid: GUID, val: u32) -> PowerEvent {
        if guid == GUID_ACDC_POWER_SOURCE {
            self.on_battery = val != 0;
            return PowerEvent::StateChanged;
        }
        if guid == GUID_POWER_SAVING_STATUS {
            self.battery_saver = val != 0;
            return PowerEvent::StateChanged;
        }
        if guid == GUID_CONSOLE_DISPLAY_STATE || guid == GUID_SESSION_DISPLAY_STATUS {
            let was_off = self.display_off;
            let now_off = val == 0;
            self.display_off = now_off;
            return if was_off && !now_off {
                PowerEvent::WakeHeal
            } else {
                PowerEvent::StateChanged
            };
        }
        if guid == GUID_LIDSWITCH_STATE_CHANGE {
            let was_closed = self.lid_closed;
            let now_closed = val == 0;
            self.lid_closed = now_closed;
            // Clamshell-safe: closing the lid does NOT force `display_off` (docked external monitors
            // stay active!), while opening the lid always triggers a visual-stability wake heal.
            if was_closed && !now_closed {
                self.display_off = false;
                return PowerEvent::WakeHeal;
            }
            return PowerEvent::StateChanged;
        }
        PowerEvent::None
    }

    /// Pure state machine for `WM_WTSSESSION_CHANGE`.
    pub fn apply_wts_event(&mut self, code: u32) -> PowerEvent {
        match code {
            WTS_SESSION_LOCK => {
                self.session_locked = true;
                PowerEvent::StateChanged
            }
            WTS_SESSION_UNLOCK => {
                let was_locked = self.session_locked;
                self.session_locked = false;
                self.display_off = false;
                if was_locked {
                    PowerEvent::WakeHeal
                } else {
                    PowerEvent::StateChanged
                }
            }
            WTS_REMOTE_CONNECT => {
                self.remote_session = true;
                PowerEvent::StateChanged
            }
            WTS_REMOTE_DISCONNECT | WTS_CONSOLE_CONNECT => {
                let was_away = self.remote_session || self.session_locked;
                self.remote_session = false;
                self.session_locked = false;
                if was_away {
                    PowerEvent::WakeHeal
                } else {
                    PowerEvent::StateChanged
                }
            }
            WTS_CONSOLE_DISCONNECT => {
                self.session_locked = true;
                PowerEvent::StateChanged
            }
            _ => PowerEvent::None,
        }
    }
}

/// Manages zero-polling Win32 power, Modern Standby (S0ix) lid/display, sleep/resume, and lock events.
pub struct PowerWatcher {
    hwnd: HWND,
    handles: Vec<HPOWERNOTIFY>,
    wts_registered: bool,
    pub state: PowerSessionState,
}

impl PowerWatcher {
    pub fn register(hwnd: HWND) -> Self {
        let guids = [
            GUID_ACDC_POWER_SOURCE,
            GUID_POWER_SAVING_STATUS,
            GUID_CONSOLE_DISPLAY_STATE,
            GUID_SESSION_DISPLAY_STATUS,
            GUID_LIDSWITCH_STATE_CHANGE,
        ];
        let mut handles = Vec::with_capacity(guids.len());
        unsafe {
            for guid in &guids {
                if let Ok(h) = RegisterPowerSettingNotification(
                    windows::Win32::Foundation::HANDLE(hwnd.0),
                    guid,
                    DEVICE_NOTIFY_WINDOW_HANDLE,
                ) {
                    handles.push(h);
                }
            }
            let wts_registered =
                WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION).is_ok();

            Self {
                hwnd,
                handles,
                wts_registered,
                state: PowerSessionState::query_initial(),
            }
        }
    }

    /// Processes WM_POWERBROADCAST (including Modern Standby lid/display & sleep/resume)
    /// and WM_WTSSESSION_CHANGE (lock/unlock/console switch).
    pub fn handle_message(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> PowerEvent {
        match msg {
            WM_POWERBROADCAST => {
                let code = wparam.0 as u32;
                if code == PBT_APMSUSPEND {
                    self.state.system_suspended = true;
                    return PowerEvent::SystemSuspend;
                }
                if code == PBT_APMRESUMEAUTOMATIC || code == PBT_APMRESUMESUSPEND {
                    self.state.system_suspended = false;
                    self.state.display_off = false;
                    let fresh = PowerSessionState::query_initial();
                    self.state.on_battery = fresh.on_battery;
                    self.state.battery_saver = fresh.battery_saver;
                    return PowerEvent::SystemResume;
                }
                if code == PBT_POWERSETTINGCHANGE && lparam.0 != 0 {
                    unsafe {
                        let setting = &*(lparam.0 as *const POWERBROADCAST_SETTING);
                        if setting.DataLength >= 4 {
                            let val = std::ptr::read_unaligned(setting.Data.as_ptr() as *const u32);
                            return self.state.apply_power_setting(setting.PowerSetting, val);
                        }
                    }
                }
                PowerEvent::None
            }
            WM_WTSSESSION_CHANGE => self.state.apply_wts_event(wparam.0 as u32),
            _ => PowerEvent::None,
        }
    }
}

impl Drop for PowerWatcher {
    fn drop(&mut self) {
        unsafe {
            for h in self.handles.drain(..) {
                let _ = UnregisterPowerSettingNotification(h);
            }
            if self.wts_registered {
                let _ = WTSUnRegisterSessionNotification(self.hwnd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lid_close_is_clamshell_safe_and_lid_open_triggers_wake_heal() {
        let mut st = PowerSessionState::default();
        let ev_close = st.apply_power_setting(GUID_LIDSWITCH_STATE_CHANGE, 0);
        assert_eq!(ev_close, PowerEvent::StateChanged);
        assert!(st.lid_closed);
        assert!(!st.display_off, "docked clamshell external monitors must not be forced off");

        let ev_open = st.apply_power_setting(GUID_LIDSWITCH_STATE_CHANGE, 1);
        assert_eq!(ev_open, PowerEvent::WakeHeal);
        assert!(!st.lid_closed);
    }

    #[test]
    fn modern_standby_session_display_off_then_on_triggers_wake_heal() {
        let mut st = PowerSessionState::default();
        assert_eq!(
            st.apply_power_setting(GUID_SESSION_DISPLAY_STATUS, 0),
            PowerEvent::StateChanged
        );
        assert!(st.display_off);
        assert_eq!(
            st.apply_power_setting(GUID_SESSION_DISPLAY_STATUS, 1),
            PowerEvent::WakeHeal
        );
        assert!(!st.display_off);
    }

    #[test]
    fn session_unlock_triggers_wake_heal() {
        let mut st = PowerSessionState::default();
        assert_eq!(st.apply_wts_event(WTS_SESSION_LOCK), PowerEvent::StateChanged);
        assert!(st.session_locked);
        assert_eq!(st.apply_wts_event(WTS_SESSION_UNLOCK), PowerEvent::WakeHeal);
        assert!(!st.session_locked);
    }
}
