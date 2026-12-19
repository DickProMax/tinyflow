use std::path::Path;

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, Shell_NotifyIconW, FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST,
    FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos, PostMessageW,
    SetForegroundWindow, SetMenuDefaultItem, TrackPopupMenu, HICON, MF_CHECKED, MF_POPUP,
    MF_SEPARATOR, MF_STRING, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON, WM_APP, WM_NULL,
};

use crate::i18n::{tr, Lang};
use crate::icon::create_app_icon;

pub const WM_TRAY_ICON: u32 = WM_APP + 10;

pub const CMD_OPEN_SETTINGS: usize = 1001;
pub const CMD_PICK_VIDEO: usize = 1002;
pub const CMD_TOGGLE_PAUSE: usize = 1003;
pub const CMD_NEXT_WALL: usize = 1004;
pub const CMD_REATTACH: usize = 1005;
pub const CMD_TRIM_VRAM: usize = 1006;
pub const CMD_SCREENSAVER: usize = 1007;
pub const CMD_QUIT: usize = 1099;
pub const CMD_RECENT_BASE: usize = 1200;
pub const CMD_RECENT_MAX: usize = 6;

pub struct TrayIcon {
    hwnd: HWND,
    uid: u32,
    icon: Option<HICON>,
    added: bool,
    last_tooltip: String,
}

impl TrayIcon {
    pub fn new(hwnd: HWND, lang: Lang) -> Self {
        let icon = create_app_icon();
        let default_tip = tr(lang).tray_tip_default;
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE
                | NIF_TIP
                | if icon.is_some() {
                    NIF_ICON
                } else {
                    Default::default()
                },
            uCallbackMessage: WM_TRAY_ICON,
            hIcon: icon.unwrap_or_default(),
            ..Default::default()
        };
        write_tip(&mut nid.szTip, default_tip);
        let added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() };
        Self {
            hwnd,
            uid: 1,
            icon,
            added,
            last_tooltip: default_tip.to_string(),
        }
    }

    pub fn is_added(&self) -> bool {
        self.added
    }

    /// Retries `Shell_NotifyIconW(NIM_ADD)` when Windows Explorer's taskbar notification host
    /// wasn't ready yet during fast logon autostart.
    pub fn ensure_added(&mut self, lang: Lang) -> bool {
        if !self.added {
            self.re_add(lang);
        }
        self.added
    }

    pub fn re_add(&mut self, lang: Lang) {
        let tip = if self.last_tooltip.is_empty() {
            tr(lang).tray_tip_default
        } else {
            self.last_tooltip.as_str()
        };
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: self.uid,
            uFlags: NIF_MESSAGE
                | NIF_TIP
                | if self.icon.is_some() {
                    NIF_ICON
                } else {
                    Default::default()
                },
            uCallbackMessage: WM_TRAY_ICON,
            hIcon: self.icon.unwrap_or_default(),
            ..Default::default()
        };
        write_tip(&mut nid.szTip, tip);
        self.added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() };
    }

    /// Updates the tray tooltip ONLY when the text actually changed, avoiding redundant
    /// cross-process `Shell_NotifyIconW(NIM_MODIFY)` RPC wakeups to `explorer.exe`.
    pub fn set_tooltip(&mut self, text: &str) {
        if self.last_tooltip == text {
            return;
        }
        self.last_tooltip.clear();
        self.last_tooltip.push_str(text);
        if !self.added {
            return;
        }
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: self.uid,
            uFlags: NIF_TIP,
            ..Default::default()
        };
        write_tip(&mut nid.szTip, text);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }
}

/// Displays the native Win32 tray context menu.
/// MUST be invoked with no `RefCell` borrow held on the controller window's state because
/// `TrackPopupMenu` runs a modal Win32 message loop that synchronously sends `WM_ENTERMENULOOP`,
/// `WM_INITMENUPOPUP`, `WM_TIMER`, etc. back into `ctrl_wnd_proc`.
pub fn show_tray_context_menu(
    hwnd: HWND,
    lang: Lang,
    is_paused: bool,
    library: &[String],
    active_video: &str,
) {
    let s = tr(lang);
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            CMD_OPEN_SETTINGS,
            &HSTRING::from(s.tray_open_settings),
        );
        let _ = SetMenuDefaultItem(menu, CMD_OPEN_SETTINGS as u32, 0);
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            CMD_PICK_VIDEO,
            &HSTRING::from(s.tray_pick_video),
        );

        // Quick-switch cascading submenu for up to 6 recent folded wallpaper families
        let families = crate::player::transcode::fold_library_families(library, active_video, Default::default());
        if !families.is_empty() {
            if let Ok(sub) = CreatePopupMenu() {
                for (i, fam) in families.iter().take(CMD_RECENT_MAX).enumerate() {
                    let name = Path::new(&fam.display_path)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&fam.display_path);
                    let flags = if fam.is_active {
                        MF_STRING | MF_CHECKED
                    } else {
                        MF_STRING
                    };
                    let _ = AppendMenuW(sub, flags, CMD_RECENT_BASE + i, &HSTRING::from(name));
                }
                let _ = AppendMenuW(
                    menu,
                    MF_POPUP,
                    sub.0 as usize,
                    &HSTRING::from(s.tray_recent),
                );
            }
        }
        if families.len() > 1 {
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                CMD_NEXT_WALL,
                &HSTRING::from(s.tray_next_wall),
            );
        }

        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

        let pause_flags = if is_paused {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        let pause_label = if is_paused { s.tray_resume } else { s.tray_pause };
        let _ = AppendMenuW(
            menu,
            pause_flags,
            CMD_TOGGLE_PAUSE,
            &HSTRING::from(pause_label),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            CMD_REATTACH,
            &HSTRING::from(s.tray_reattach),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            CMD_SCREENSAVER,
            &HSTRING::from(s.tray_screensaver),
        );
        let _ = AppendMenuW(menu, MF_STRING, CMD_TRIM_VRAM, &HSTRING::from(s.tray_trim));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, &HSTRING::from(s.tray_quit));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        // KB135788: force task switch so clicking outside always dismisses the tray menu cleanly.
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        unsafe {
            let nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: self.uid,
                ..Default::default()
            };
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            if let Some(icon) = self.icon.take() {
                let _ = DestroyIcon(icon);
            }
        }
    }
}

fn write_tip(buf: &mut [u16; 128], text: &str) {
    let mut i = 0;
    for unit in text.encode_utf16() {
        if i >= 127 {
            break;
        }
        buf[i] = unit;
        i += 1;
    }
    buf[i] = 0;
}

/// Opens the native Windows 11 file picker filtered to supported hardware-decoded video formats,
/// allowing the user to select one or multiple video files (multi-select auto-adds to the video group).
pub fn pick_video_files(owner: HWND, lang: Lang) -> Vec<String> {
    let s = tr(lang);
    let title_h = HSTRING::from(s.picker_title);
    let vid_name = HSTRING::from(s.picker_videos);
    let vid_spec = HSTRING::from("*.mp4;*.mov;*.m4v;*.mkv;*.wmv;*.webm");
    let all_name = HSTRING::from(s.picker_all);
    let all_spec = HSTRING::from("*.*");

    unsafe {
        let Ok(dialog): windows::core::Result<IFileOpenDialog> =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
        else {
            return Vec::new();
        };
        let _ = dialog.SetTitle(&title_h);
        let filters = [
            COMDLG_FILTERSPEC {
                pszName: PCWSTR(vid_name.as_ptr()),
                pszSpec: PCWSTR(vid_spec.as_ptr()),
            },
            COMDLG_FILTERSPEC {
                pszName: PCWSTR(all_name.as_ptr()),
                pszSpec: PCWSTR(all_spec.as_ptr()),
            },
        ];
        let _ = dialog.SetFileTypes(&filters);
        let opts = dialog.GetOptions().unwrap_or_default();
        let _ = dialog.SetOptions(
            opts | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR | FOS_ALLOWMULTISELECT,
        );

        if dialog.Show(owner).is_err() {
            return Vec::new();
        }
        let Ok(results) = dialog.GetResults() else {
            return Vec::new();
        };
        let count = results.GetCount().unwrap_or(0);
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            if let Ok(item) = results.GetItemAt(i) {
                if let Ok(pwstr) = item.GetDisplayName(SIGDN_FILESYSPATH) {
                    if let Ok(path) = pwstr.to_string() {
                        if !path.is_empty() {
                            out.push(path);
                        }
                    }
                    windows::Win32::System::Com::CoTaskMemFree(Some(pwstr.0 as *const _));
                }
            }
        }
        out
    }
}

/// Opens the native Windows 11 single-file picker filtered to supported video formats.
pub fn pick_video_file(owner: HWND, lang: Lang) -> Option<String> {
    let s = tr(lang);
    let title_h = HSTRING::from(s.picker_title);
    let vid_name = HSTRING::from(s.picker_videos);
    let vid_spec = HSTRING::from("*.mp4;*.mov;*.m4v;*.mkv;*.wmv;*.webm");
    let all_name = HSTRING::from(s.picker_all);
    let all_spec = HSTRING::from("*.*");

    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let _ = dialog.SetTitle(&title_h);
        let filters = [
            COMDLG_FILTERSPEC {
                pszName: PCWSTR(vid_name.as_ptr()),
                pszSpec: PCWSTR(vid_spec.as_ptr()),
            },
            COMDLG_FILTERSPEC {
                pszName: PCWSTR(all_name.as_ptr()),
                pszSpec: PCWSTR(all_spec.as_ptr()),
            },
        ];
        let _ = dialog.SetFileTypes(&filters);
        let opts = dialog.GetOptions().unwrap_or_default();
        let _ = dialog.SetOptions(opts | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR);

        dialog.Show(owner).ok()?;
        let item = dialog.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = pwstr.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(pwstr.0 as *const _));
        path
    }
}

/// Opens the native Windows 11 file picker filtered to `.exe` files and returns its lowercase basename.
pub fn pick_executable_name(owner: HWND, lang: Lang) -> Option<String> {
    let s = tr(lang);
    let title_h = HSTRING::from(s.picker_exe_title);
    let exe_name = HSTRING::from(s.picker_exes);
    let exe_spec = HSTRING::from("*.exe");

    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let _ = dialog.SetTitle(&title_h);
        let filters = [COMDLG_FILTERSPEC {
            pszName: PCWSTR(exe_name.as_ptr()),
            pszSpec: PCWSTR(exe_spec.as_ptr()),
        }];
        let _ = dialog.SetFileTypes(&filters);
        let opts = dialog.GetOptions().unwrap_or_default();
        let _ = dialog.SetOptions(opts | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR);

        dialog.Show(owner).ok()?;
        let item = dialog.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = pwstr.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(pwstr.0 as *const _));
        path.and_then(|p| {
            Path::new(&p)
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.to_ascii_lowercase())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};

    #[test]
    fn file_open_dialog_com_setup_succeeds() {
        unsafe {
            let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
                    .expect("IFileOpenDialog COM creation must succeed in STA");
            let title = HSTRING::from(tr(Lang::Zh).picker_title);
            let vid_name = HSTRING::from(tr(Lang::Zh).picker_videos);
            let vid_spec = HSTRING::from("*.mp4;*.mov;*.m4v;*.mkv;*.wmv;*.webm");
            dialog.SetTitle(&title).expect("SetTitle");
            let filters = [COMDLG_FILTERSPEC {
                pszName: PCWSTR(vid_name.as_ptr()),
                pszSpec: PCWSTR(vid_spec.as_ptr()),
            }];
            dialog.SetFileTypes(&filters).expect("SetFileTypes");
            let opts = dialog.GetOptions().unwrap_or_default();
            dialog
                .SetOptions(opts | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR)
                .expect("SetOptions");
            drop(dialog);
            if com_ok {
                CoUninitialize();
            }
        }
    }
}
