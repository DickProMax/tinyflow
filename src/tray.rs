use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, Shell_NotifyIconW, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM,
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos, SetForegroundWindow,
    SetMenuDefaultItem, TrackPopupMenu, HICON, MF_CHECKED, MF_SEPARATOR, MF_STRING,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON, WM_APP,
};

use crate::icon::create_app_icon;

pub const WM_TRAY_ICON: u32 = WM_APP + 10;

pub const CMD_OPEN_SETTINGS: usize = 1001;
pub const CMD_PICK_VIDEO: usize = 1002;
pub const CMD_TOGGLE_PAUSE: usize = 1003;
pub const CMD_REATTACH: usize = 1004;
pub const CMD_TRIM_VRAM: usize = 1005;
pub const CMD_QUIT: usize = 1099;

pub struct TrayIcon {
    hwnd: HWND,
    uid: u32,
    icon: Option<HICON>,
}

impl TrayIcon {
    pub fn new(hwnd: HWND) -> Self {
        let icon = create_app_icon();
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_TIP | if icon.is_some() { NIF_ICON } else { Default::default() },
            uCallbackMessage: WM_TRAY_ICON,
            hIcon: icon.unwrap_or_default(),
            ..Default::default()
        };
        write_tip(&mut nid.szTip, "TinyFlow — 极致省电动态壁纸");
        unsafe {
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        }
        Self {
            hwnd,
            uid: 1,
            icon,
        }
    }

    pub fn re_add(&self) {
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
        write_tip(&mut nid.szTip, "TinyFlow — 极致省电动态壁纸");
        unsafe {
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        }
    }

    pub fn set_tooltip(&self, text: &str) {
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

    pub fn show_context_menu(&self, is_paused: bool) {
        unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN_SETTINGS, w!("打开 TinyFlow 设置..."));
            let _ = SetMenuDefaultItem(menu, CMD_OPEN_SETTINGS as u32, 0);
            let _ = AppendMenuW(menu, MF_STRING, CMD_PICK_VIDEO, w!("快速选择视频壁纸..."));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

            let pause_flags = if is_paused {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            };
            let pause_label = if is_paused {
                w!("已暂停（点击恢复）")
            } else {
                w!("暂停动态壁纸")
            };
            let _ = AppendMenuW(menu, pause_flags, CMD_TOGGLE_PAUSE, pause_label);
            let _ = AppendMenuW(menu, MF_STRING, CMD_REATTACH, w!("重建桌面挂载层"));
            let _ = AppendMenuW(menu, MF_STRING, CMD_TRIM_VRAM, w!("立即回收显存/内存"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, w!("退出 TinyFlow"));

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = TrackPopupMenu(
                menu,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
                pt.x,
                pt.y,
                0,
                self.hwnd,
                None,
            );
            let _ = DestroyMenu(menu);
        }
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

/// Opens the native Windows 11 file picker filtered to supported hardware-decoded video formats.
pub fn pick_video_file(owner: HWND) -> Option<String> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let _ = dialog.SetTitle(w!("选择视频壁纸 — TinyFlow"));
        let filters = [
            COMDLG_FILTERSPEC {
                pszName: w!("视频文件 (*.mp4;*.mov;*.m4v;*.mkv;*.wmv;*.webm)"),
                pszSpec: w!("*.mp4;*.mov;*.m4v;*.mkv;*.wmv;*.webm"),
            },
            COMDLG_FILTERSPEC {
                pszName: w!("所有文件 (*.*)"),
                pszSpec: w!("*.*"),
            },
        ];
        let _ = dialog.SetFileTypes(&filters);
        let opts = dialog.GetOptions().unwrap_or_default();
        let _ = dialog.SetOptions(opts | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM);

        dialog.Show(owner).ok()?;
        let item = dialog.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = pwstr.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(pwstr.0 as *const _));
        path
    }
}
