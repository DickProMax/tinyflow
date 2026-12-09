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

// Standard Windows Power Setting GUIDs (winnt.h / poclass.h)
const GUID_ACDC_POWER_SOURCE: GUID = GUID::from_u128(0x5D3E9A59_E9D5_4B00_A6BD_FF34FF516548);
const GUID_POWER_SAVING_STATUS: GUID = GUID::from_u128(0xE00958C0_C213_4ACE_AC77_FECCED2EEEA5);
const GUID_CONSOLE_DISPLAY_STATE: GUID = GUID::from_u128(0x6FE69556_704A_47A0_8F24_C28D936FDA47);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerEvent {
    None,
    StateChanged,
    SystemSuspend,
    SystemResume,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PowerSessionState {
    pub on_battery: bool,
    pub battery_saver: bool,
    pub display_off: bool,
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
}

/// Manages zero-polling Win32 power, sleep/resume, and lock-screen notifications.
pub struct PowerWatcher {
    hwnd: HWND,
    h_acdc: Option<HPOWERNOTIFY>,
    h_saver: Option<HPOWERNOTIFY>,
    h_display: Option<HPOWERNOTIFY>,
    wts_registered: bool,
    pub state: PowerSessionState,
}

impl PowerWatcher {
    pub fn register(hwnd: HWND) -> Self {
        unsafe {
            let h_acdc = RegisterPowerSettingNotification(
                windows::Win32::Foundation::HANDLE(hwnd.0),
                &GUID_ACDC_POWER_SOURCE,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            )
            .ok();
            let h_saver = RegisterPowerSettingNotification(
                windows::Win32::Foundation::HANDLE(hwnd.0),
                &GUID_POWER_SAVING_STATUS,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            )
            .ok();
            let h_display = RegisterPowerSettingNotification(
                windows::Win32::Foundation::HANDLE(hwnd.0),
                &GUID_CONSOLE_DISPLAY_STATE,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            )
            .ok();
            let wts_registered =
                WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION).is_ok();

            Self {
                hwnd,
                h_acdc,
                h_saver,
                h_display,
                wts_registered,
                state: PowerSessionState::query_initial(),
            }
        }
    }

    /// Processes WM_POWERBROADCAST (including sleep/resume) and WM_WTSSESSION_CHANGE.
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
                            if setting.PowerSetting == GUID_ACDC_POWER_SOURCE {
                                self.state.on_battery = val != 0;
                                return PowerEvent::StateChanged;
                            } else if setting.PowerSetting == GUID_POWER_SAVING_STATUS {
                                self.state.battery_saver = val != 0;
                                return PowerEvent::StateChanged;
                            } else if setting.PowerSetting == GUID_CONSOLE_DISPLAY_STATE {
                                self.state.display_off = val == 0;
                                return PowerEvent::StateChanged;
                            }
                        }
                    }
                }
                PowerEvent::None
            }
            WM_WTSSESSION_CHANGE => {
                let code = wparam.0 as u32;
                match code {
                    WTS_SESSION_LOCK => {
                        self.state.session_locked = true;
                        PowerEvent::StateChanged
                    }
                    WTS_SESSION_UNLOCK => {
                        self.state.session_locked = false;
                        PowerEvent::StateChanged
                    }
                    WTS_REMOTE_CONNECT => {
                        self.state.remote_session = true;
                        PowerEvent::StateChanged
                    }
                    WTS_REMOTE_DISCONNECT | WTS_CONSOLE_CONNECT => {
                        self.state.remote_session = false;
                        PowerEvent::StateChanged
                    }
                    WTS_CONSOLE_DISCONNECT => {
                        self.state.session_locked = true;
                        PowerEvent::StateChanged
                    }
                    _ => PowerEvent::None,
                }
            }
            _ => PowerEvent::None,
        }
    }
}

impl Drop for PowerWatcher {
    fn drop(&mut self) {
        unsafe {
            if let Some(h) = self.h_acdc.take() {
                let _ = UnregisterPowerSettingNotification(h);
            }
            if let Some(h) = self.h_saver.take() {
                let _ = UnregisterPowerSettingNotification(h);
            }
            if let Some(h) = self.h_display.take() {
                let _ = UnregisterPowerSettingNotification(h);
            }
            if self.wts_registered {
                let _ = WTSUnRegisterSessionNotification(self.hwnd);
            }
        }
    }
}
