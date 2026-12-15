use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows::core::{w, Interface, HSTRING, PCWSTR};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::UI::Shell::{
    IShellLinkW, SHChangeNotify, ShellExecuteW, ShellLink, SHCNE_ASSOCCHANGED, SHCNF_IDLIST,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, MB_ICONINFORMATION, MB_OK, SW_SHOWNORMAL,
};

use crate::config::{set_autostart_enabled, AppConfig};
use crate::ipc;

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

const UNINSTALL_KEY: PCWSTR =
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\TinyFlow");

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallStatus {
    InstalledAndRunningFromInstallDir,
    InstalledElsewhere(PathBuf),
    PortableInDownloads,
    Portable,
}

pub fn install_dir() -> PathBuf {
    AppConfig::config_dir()
}

pub fn installed_exe_path() -> PathBuf {
    install_dir().join("tinyflow.exe")
}

pub fn start_menu_dir() -> Option<PathBuf> {
    let appdata = std::env::var("APPDATA").ok()?;
    Some(
        PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("TinyFlow"),
    )
}

pub fn detect_install_status() -> InstallStatus {
    let target = installed_exe_path();
    let current = std::env::current_exe().unwrap_or_default();

    if same_path(&current, &target) {
        return InstallStatus::InstalledAndRunningFromInstallDir;
    }
    if target.exists() {
        return InstallStatus::InstalledElsewhere(target);
    }

    let cur_lower = current.to_string_lossy().to_ascii_lowercase();
    if cur_lower.contains("\\downloads\\")
        || cur_lower.contains("\\temp\\")
        || cur_lower.contains("\\desktop\\")
    {
        return InstallStatus::PortableInDownloads;
    }

    InstallStatus::Portable
}

/// Installs TinyFlow into `%LOCALAPPDATA%\TinyFlow\tinyflow.exe` (no admin UAC required),
/// extracts the self-extracting 2K default wallpaper trailer first, strips the 26.9 MB overlay
/// so the resident installed binary is `~1.1 MB`, creates Start Menu shortcuts, and registers
/// a standard Windows 11 Uninstall entry.
pub fn install_self(enable_autostart: bool, relaunch_daemon: bool) -> Result<PathBuf, String> {
    let dir = install_dir();
    let target = installed_exe_path();
    let current = std::env::current_exe().map_err(|e| format!("无法获取当前程序路径: {e}"))?;

    fs::create_dir_all(&dir).map_err(|e| format!("无法创建安装目录: {e}"))?;

    // Extract default 2K wallpaper from PE trailer BEFORE stripping the installed executable!
    let _ = AppConfig::ensure_default_wallpaper_file();

    let old_target = dir.join("tinyflow.exe.old");
    if !same_path(&current, &target) {
        // Gracefully stop any running installed daemon before overwriting the binary.
        let _ = ipc::send_command("QUIT");
        std::thread::sleep(std::time::Duration::from_millis(350));

        // Clean up any leftover `.exe.old` from a prior live upgrade.
        let _ = fs::remove_file(&old_target);

        // Retry stripped copy briefly in case the exiting daemon is still releasing its file lock;
        // if an open `--settings` window still holds a lock on `target`, rename it to `.exe.old`
        // (allowed by NTFS on running executables) so in-place upgrade succeeds cleanly!
        let mut last_err = String::new();
        let mut copied = false;
        for attempt in 0..8 {
            match crate::config::copy_exe_stripped(&current, &target) {
                Ok(_) => {
                    copied = true;
                    break;
                }
                Err(e) => {
                    last_err = e.to_string();
                    if attempt == 2 && target.exists() {
                        let _ = fs::rename(&target, &old_target);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
            }
        }
        if !copied {
            return Err(format!("写入 {} 失败: {}", target.display(), last_err));
        }
    } else if crate::config::inspect_exe_trailer(&target).is_some() {
        // User placed the full self-extracting binary directly into `%LOCALAPPDATA%\TinyFlow`
        // and ran `--install`: strip the 26.9 MB trailer in-place via NTFS live rename!
        let _ = fs::remove_file(&old_target);
        if fs::rename(&target, &old_target).is_ok() {
            if crate::config::copy_exe_stripped(&old_target, &target).is_err() {
                let _ = fs::rename(&old_target, &target);
            } else {
                let _ = fs::remove_file(&old_target);
            }
        }
    }

    create_start_menu_shortcuts(&target)?;
    register_uninstall_entry(&target)?;
    // Notify Windows Shell so Explorer & Start Menu immediately refresh tinyflow.exe's icon cache.
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
    }

    if enable_autostart {
        set_autostart_to_path(&target);
    }

    if relaunch_daemon {
        let _ = Command::new(&target).arg("--silent").spawn();
    }

    Ok(target)
}

/// Cleanly uninstalls TinyFlow: stops daemon, removes autostart, Start Menu shortcuts,
/// Windows Uninstall registry key, and schedules self-removal of the installed binary.
pub fn uninstall_self(remove_config: bool, show_dialog: bool) -> Result<(), String> {
    uninstall_self_with_owner(remove_config, show_dialog, None)
}

pub fn uninstall_self_with_owner(
    remove_config: bool,
    show_dialog: bool,
    owner: Option<HWND>,
) -> Result<(), String> {
    let saved_cfg = AppConfig::load();
    let _ = ipc::send_command("QUIT");
    std::thread::sleep(std::time::Duration::from_millis(350));

    // Restore the user's original Windows static wallpaper if TinyFlow had synced frame 0.
    if !saved_cfg.original_static_wallpaper.is_empty() {
        crate::desktop::static_wall::restore_original_wallpaper_blocking(
            &saved_cfg.original_static_wallpaper,
            saved_cfg.original_static_position,
        );
    }
    crate::desktop::static_wall::cleanup_fallback_bmps();
    crate::ui::thumbnails::cleanup_thumbnail_cache();

    let _ = set_autostart_enabled(false);
    remove_start_menu_shortcuts();
    unregister_uninstall_entry();

    let dir = install_dir();
    let target = installed_exe_path();

    if remove_config {
        let _ = fs::remove_file(AppConfig::config_path());
    }

    let current = std::env::current_exe().unwrap_or_default();
    if target.exists() {
        if same_path(&current, &target) {
            // Schedule delayed deletion after this process exits.
            let target_str = target.display().to_string();
            let dir_str = dir.display().to_string();
            let script = if remove_config {
                format!(
                    "ping 127.0.0.1 -n 2 >nul & del /f /q \"{}\" & rmdir /q \"{}\"",
                    target_str, dir_str
                )
            } else {
                format!("ping 127.0.0.1 -n 2 >nul & del /f /q \"{}\"", target_str)
            };
            let _ = Command::new("cmd").args(["/C", &script]).spawn();
        } else {
            let _ = fs::remove_file(&target);
            if remove_config {
                let _ = fs::remove_dir(&dir);
            }
        }
    }

    if show_dialog {
        let lang = AppConfig::load().language.resolve();
        let s = crate::i18n::tr(lang);
        let body = HSTRING::from(s.uninstall_done_body);
        let title = HSTRING::from(s.uninstall_done_title);
        unsafe {
            MessageBoxW(
                owner.unwrap_or_default(),
                &body,
                &title,
                MB_OK | MB_ICONINFORMATION,
            );
        }
    }

    Ok(())
}

/// Opens `%LOCALAPPDATA%\TinyFlow` in Windows File Explorer.
pub fn open_install_folder() {
    let dir = install_dir();
    let _ = fs::create_dir_all(&dir);
    let wide = HSTRING::from(dir.as_os_str());
    unsafe {
        let _ = ShellExecuteW(None, w!("open"), &wide, None, None, SW_SHOWNORMAL);
    }
}

/// Opens the project GitHub Releases page in the user's default browser.
pub fn open_releases_page() {
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            w!("https://github.com/DickProMax/tinyflow/releases"),
            None,
            None,
            SW_SHOWNORMAL,
        );
    }
}

/// Public GitHub repository URL for starring and sharing.
pub const GITHUB_REPO_URL: &str = "https://github.com/DickProMax/tinyflow";

/// Opens the project GitHub repository page in the user's default browser for starring.
pub fn open_github_star_page() {
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            w!("https://github.com/DickProMax/tinyflow"),
            None,
            None,
            SW_SHOWNORMAL,
        );
    }
}

/// Copies UTF-8 text to the Windows clipboard as `CF_UNICODETEXT`.
pub fn copy_text_to_clipboard(text: &str) -> bool {
    const CF_UNICODETEXT: u32 = 13;
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide.len() * std::mem::size_of::<u16>();
    unsafe {
        if OpenClipboard(None).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, byte_len) else {
            let _ = CloseClipboard();
            return false;
        };
        let ptr = GlobalLock(hmem) as *mut u16;
        if ptr.is_null() {
            let _ = GlobalFree(hmem);
            let _ = CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(hmem);
        let ok = SetClipboardData(CF_UNICODETEXT, HANDLE(hmem.0)).is_ok();
        if !ok {
            let _ = GlobalFree(hmem);
        }
        let _ = CloseClipboard();
        ok
    }
}

/// Reads plain Unicode text (`CF_UNICODETEXT`) from the Windows clipboard, capped safely at 256 UTF-16 code units.
pub fn read_text_from_clipboard() -> Option<String> {
    const CF_UNICODETEXT: u32 = 13;
    unsafe {
        if OpenClipboard(None).is_err() {
            return None;
        }
        let result = (|| {
            let h = GetClipboardData(CF_UNICODETEXT).ok()?;
            let hmem = HGLOBAL(h.0);
            let ptr = GlobalLock(hmem) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while len < 256 && *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let text = String::from_utf16_lossy(slice);
            let _ = GlobalUnlock(hmem);
            Some(text)
        })();
        let _ = CloseClipboard();
        result
    }
}

fn create_start_menu_shortcuts(exe_path: &Path) -> Result<(), String> {
    let Some(sm_dir) = start_menu_dir() else {
        return Ok(());
    };
    fs::create_dir_all(&sm_dir).map_err(|e| format!("无法创建开始菜单目录: {e}"))?;
    // Remove legacy split "TinyFlow 设置.lnk" so Start Menu has one unified TinyFlow app.
    let _ = fs::remove_file(sm_dir.join("TinyFlow 设置.lnk"));

    unsafe {
        let com_inited = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let r1 = write_shortcut(
            &sm_dir.join("TinyFlow.lnk"),
            exe_path,
            "",
            "TinyFlow 极致省电动态壁纸",
        );
        if com_inited {
            CoUninitialize();
        }
        r1?;
    }
    Ok(())
}

unsafe fn write_shortcut(
    lnk_path: &Path,
    exe_path: &Path,
    args: &str,
    desc: &str,
) -> Result<(), String> {
    let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
        .map_err(|e| format!("创建 ShellLink 失败: {e}"))?;
    let exe_h = HSTRING::from(exe_path.as_os_str());
    let dir_h = exe_path
        .parent()
        .map(|p| HSTRING::from(p.as_os_str()))
        .unwrap_or_default();
    let args_h = HSTRING::from(args);
    let desc_h = HSTRING::from(desc);

    link.SetPath(&exe_h)
        .map_err(|e| format!("SetPath 失败: {e}"))?;
    let _ = link.SetWorkingDirectory(&dir_h);
    if !args.is_empty() {
        let _ = link.SetArguments(&args_h);
    }
    let _ = link.SetDescription(&desc_h);
    let _ = link.SetIconLocation(&exe_h, 0);

    let persist: IPersistFile = link
        .cast()
        .map_err(|e| format!("QueryInterface IPersistFile 失败: {e}"))?;
    let lnk_h = HSTRING::from(lnk_path.as_os_str());
    persist
        .Save(&lnk_h, true)
        .map_err(|e| format!("保存快捷方式失败: {e}"))?;
    Ok(())
}

fn remove_start_menu_shortcuts() {
    if let Some(sm_dir) = start_menu_dir() {
        let _ = fs::remove_dir_all(sm_dir);
    }
}

fn register_uninstall_entry(exe_path: &Path) -> Result<(), String> {
    let dir = exe_path.parent().unwrap_or_else(|| Path::new("."));
    let size_kb = fs::metadata(exe_path)
        .map(|m| (m.len() / 1024).max(1) as u32)
        .unwrap_or(550);
    let uninstall_cmd = format!("\"{}\" --uninstall", exe_path.display());

    unsafe {
        let mut hkey = HKEY::default();
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            UNINSTALL_KEY,
            0,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
        .ok()
        .map_err(|e| format!("写入卸载注册表失败: {e}"))?;

        set_reg_sz(hkey, w!("DisplayName"), "TinyFlow");
        set_reg_sz(hkey, w!("DisplayVersion"), APP_VERSION);
        set_reg_sz(hkey, w!("Publisher"), "DickProMax");
        set_reg_sz(hkey, w!("DisplayIcon"), &exe_path.display().to_string());
        set_reg_sz(hkey, w!("InstallLocation"), &dir.display().to_string());
        set_reg_sz(hkey, w!("UninstallString"), &uninstall_cmd);
        set_reg_sz(
            hkey,
            w!("URLInfoAbout"),
            "https://github.com/DickProMax/tinyflow",
        );
        set_reg_dword(hkey, w!("EstimatedSize"), size_kb);
        set_reg_dword(hkey, w!("NoModify"), 1);
        set_reg_dword(hkey, w!("NoRepair"), 1);

        let _ = RegCloseKey(hkey);
    }
    Ok(())
}

fn unregister_uninstall_entry() {
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, UNINSTALL_KEY);
    }
}

fn set_autostart_to_path(exe_path: &Path) {
    let _ = crate::config::set_autostart_for_exe(exe_path, true);
}

unsafe fn set_reg_sz(hkey: HKEY, name: PCWSTR, value: &str) {
    let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
    let _ = RegSetValueExW(hkey, name, 0, REG_SZ, Some(bytes));
}

unsafe fn set_reg_dword(hkey: HKEY, name: PCWSTR, value: u32) {
    let bytes = value.to_le_bytes();
    let _ = RegSetValueExW(hkey, name, 0, REG_DWORD, Some(&bytes));
}

fn same_path(a: &Path, b: &Path) -> bool {
    let sa = a.to_string_lossy().to_ascii_lowercase();
    let sb = b.to_string_lossy().to_ascii_lowercase();
    !sa.is_empty() && sa == sb
}
