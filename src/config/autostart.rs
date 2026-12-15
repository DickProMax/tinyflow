use std::path::Path;

use windows::core::{w, Interface, BSTR, PCWSTR, VARIANT};
use windows::Win32::Foundation::{VARIANT_FALSE, VARIANT_TRUE};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE,
    REG_SZ,
};
use windows::Win32::System::TaskScheduler::{
    IExecAction, ILogonTrigger, ITaskService, TaskScheduler, TASK_ACTION_EXEC,
    TASK_CREATE_OR_UPDATE, TASK_INSTANCES_IGNORE_NEW, TASK_LOGON_INTERACTIVE_TOKEN,
    TASK_RUNLEVEL_LUA, TASK_TRIGGER_LOGON,
};

const RUN_SUBKEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const STARTUP_APPROVED_RUN_SUBKEY: PCWSTR =
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
const RUN_VALUE: PCWSTR = w!("TinyFlow");
const AUTOSTART_TASK_NAME: &str = "TinyFlowAutostart";

pub(super) fn current_windows_user_id() -> Option<String> {
    let user = std::env::var("USERNAME").ok()?;
    let user = user.trim();
    if user.is_empty() {
        return None;
    }
    if let Ok(domain) = std::env::var("USERDOMAIN") {
        let domain = domain.trim();
        if !domain.is_empty() {
            return Some(format!("{domain}\\{user}"));
        }
    }
    Some(user.to_string())
}

/// Checks whether the zero-UAC fast logon Task Scheduler entry (`\TinyFlowAutostart`) exists and is enabled.
pub fn has_fast_autostart_task() -> bool {
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let res = (|| -> windows::core::Result<bool> {
            let service: ITaskService =
                CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
            let empty = VARIANT::default();
            service.Connect(&empty, &empty, &empty, &empty)?;
            let root = service.GetFolder(&BSTR::from("\\"))?;
            let task = root.GetTask(&BSTR::from(AUTOSTART_TASK_NAME))?;
            let enabled = task.Enabled().unwrap_or(VARIANT_TRUE);
            Ok(enabled == VARIANT_TRUE)
        })();
        if com_ok {
            CoUninitialize();
        }
        res.unwrap_or(false)
    }
}

/// Registers or removes the zero-UAC user-level Task Scheduler logon task (`\TinyFlowAutostart`).
/// Unlike `HKCU\...\Run` (which Windows 11 throttles by 30-60s behind heavy startup apps),
/// a per-user `TASK_TRIGGER_LOGON` task launches TinyFlow within ~1-2 seconds of desktop logon
/// without requiring administrator/UAC privileges.
fn set_fast_autostart_task(exe: Option<&Path>) -> bool {
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let res = (|| -> windows::core::Result<bool> {
            let service: ITaskService =
                CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
            let empty = VARIANT::default();
            service.Connect(&empty, &empty, &empty, &empty)?;
            let root = service.GetFolder(&BSTR::from("\\"))?;

            let Some(exe_path) = exe else {
                // Ignore "task not found" errors when deleting.
                let _ = root.DeleteTask(&BSTR::from(AUTOSTART_TASK_NAME), 0);
                return Ok(true);
            };

            let Some(user_id) = current_windows_user_id() else {
                return Ok(false);
            };

            let td = service.NewTask(0)?;
            if let Ok(info) = td.RegistrationInfo() {
                let _ = info.SetDescription(&BSTR::from(
                    "Launch TinyFlow wallpaper engine immediately at user logon",
                ));
            }
            if let Ok(principal) = td.Principal() {
                let _ = principal.SetLogonType(TASK_LOGON_INTERACTIVE_TOKEN);
                let _ = principal.SetRunLevel(TASK_RUNLEVEL_LUA);
            }
            if let Ok(settings) = td.Settings() {
                // Critical for laptops: always start and stay alive on battery power with no 72h cap.
                let _ = settings.SetDisallowStartIfOnBatteries(VARIANT_FALSE);
                let _ = settings.SetStopIfGoingOnBatteries(VARIANT_FALSE);
                let _ = settings.SetExecutionTimeLimit(&BSTR::from("PT0S"));
                let _ = settings.SetStartWhenAvailable(VARIANT_TRUE);
                let _ = settings.SetMultipleInstances(TASK_INSTANCES_IGNORE_NEW);
            }

            let triggers = td.Triggers()?;
            let trigger = triggers.Create(TASK_TRIGGER_LOGON)?;
            let logon_trigger: ILogonTrigger = trigger.cast()?;
            logon_trigger.SetUserId(&BSTR::from(user_id.as_str()))?;

            let actions = td.Actions()?;
            let action = actions.Create(TASK_ACTION_EXEC)?;
            let exec_action: IExecAction = action.cast()?;
            exec_action.SetPath(&BSTR::from(exe_path.to_string_lossy().as_ref()))?;
            exec_action.SetArguments(&BSTR::from("--silent"))?;
            if let Some(dir) = exe_path.parent() {
                let _ = exec_action
                    .SetWorkingDirectory(&BSTR::from(dir.to_string_lossy().as_ref()));
            }

            let _ = root.RegisterTaskDefinition(
                &BSTR::from(AUTOSTART_TASK_NAME),
                &td,
                TASK_CREATE_OR_UPDATE.0,
                &empty,
                &empty,
                TASK_LOGON_INTERACTIVE_TOKEN,
                &empty,
            )?;
            Ok(true)
        })();
        if com_ok {
            CoUninitialize();
        }
        res.unwrap_or(false)
    }
}

pub(super) fn is_startup_approved_byte_enabled(first_byte: u8) -> bool {
    // Windows StartupApproved convention: even first byte (e.g. 0x02) = enabled,
    // odd first byte (e.g. 0x03) = disabled via Task Manager.
    (first_byte & 1) == 0
}

fn is_run_key_approved_enabled() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            STARTUP_APPROVED_RUN_SUBKEY,
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return true;
        }
        let mut buf = [0u8; 16];
        let mut size = buf.len() as u32;
        let approved = if RegQueryValueExW(
            hkey,
            RUN_VALUE,
            None,
            None,
            Some(buf.as_mut_ptr()),
            Some(&mut size),
        )
        .is_ok()
            && size >= 1
        {
            is_startup_approved_byte_enabled(buf[0])
        } else {
            true
        };
        let _ = RegCloseKey(hkey);
        approved
    }
}

fn clear_startup_approved_disabled() {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            STARTUP_APPROVED_RUN_SUBKEY,
            0,
            KEY_SET_VALUE,
            &mut hkey,
        )
        .is_ok()
        {
            let _ = RegDeleteValueW(hkey, RUN_VALUE);
            let _ = RegCloseKey(hkey);
        }
    }
}

fn has_run_key_enabled() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, 0, KEY_READ, &mut hkey).is_err() {
            return false;
        }
        let mut size = 0u32;
        let exists = RegQueryValueExW(hkey, RUN_VALUE, None, None, None, Some(&mut size)).is_ok()
            && size > 0;
        let _ = RegCloseKey(hkey);
        exists && is_run_key_approved_enabled()
    }
}

pub fn is_autostart_enabled() -> bool {
    has_fast_autostart_task() || has_run_key_enabled()
}

pub fn set_autostart_for_exe(exe: &Path, enable: bool) -> bool {
    let task_ok = if enable {
        set_fast_autostart_task(Some(exe))
    } else {
        set_fast_autostart_task(None)
    };

    let run_ok = unsafe {
        let mut hkey = HKEY::default();
        let opened = if enable {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                RUN_SUBKEY,
                0,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut hkey,
                None,
            )
            .is_ok()
        } else {
            RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, 0, KEY_SET_VALUE, &mut hkey).is_ok()
        };
        if !opened {
            !enable
        } else {
            let ok = if enable {
                clear_startup_approved_disabled();
                let cmd = format!("\"{}\" --silent", exe.display());
                let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
                let bytes =
                    std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
                RegSetValueExW(hkey, RUN_VALUE, 0, REG_SZ, Some(bytes)).is_ok()
            } else {
                let _ = RegDeleteValueW(hkey, RUN_VALUE);
                true
            };
            let _ = RegCloseKey(hkey);
            ok
        }
    };

    if enable {
        task_ok || run_ok
    } else {
        task_ok && run_ok
    }
}

pub fn set_autostart_enabled(enable: bool) -> bool {
    if enable {
        if let Ok(exe) = std::env::current_exe() {
            set_autostart_for_exe(&exe, true)
        } else {
            false
        }
    } else {
        set_autostart_for_exe(Path::new(""), false)
    }
}

