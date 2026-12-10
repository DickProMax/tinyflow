use std::sync::Once;

use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_TRANSITIONS_FORCEDISABLED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, EnumWindows, FindWindowExW, FindWindowW,
    GetClassNameW, GetParent, GetWindow, GetWindowLongPtrW, GetWindowRect, IsWindow,
    IsWindowVisible, RegisterClassExW, SendMessageTimeoutW, SetParent, SetWindowPos, ShowWindow, GWL_EXSTYLE,
    GW_HWNDNEXT, HTTRANSPARENT, HWND_BOTTOM, SMTO_NORMAL, SWP_NOACTIVATE, SWP_SHOWWINDOW,
    SW_SHOWNOACTIVATE, WM_ERASEBKGND, WM_NCHITTEST, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN,
    WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
};

use super::MonitorDescriptor;

const HOST_CLASS: PCWSTR = w!("TinyFlowWallpaperHost");
static REGISTER_ONCE: Once = Once::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopTopology {
    /// Windows 11 24H2 / 25H2+ (Build 26100+): Progman has WS_EX_NOREDIRECTIONBITMAP,
    /// SHELLDLL_DefView and WorkerW are children of Progman.
    RaisedDesktop,
    /// Windows 10 / Windows 11 22H2–23H2: top-level WorkerW sits behind SHELLDLL_DefView.
    LegacyWorkerW,
    /// Fallback when Progman/WorkerW is unavailable (e.g. non-interactive session).
    FallbackBottom,
}

impl DesktopTopology {
    pub fn label(self) -> &'static str {
        match self {
            Self::RaisedDesktop => "Win11 24H2+ RaisedDesktop",
            Self::LegacyWorkerW => "Legacy WorkerW",
            Self::FallbackBottom => "Fallback Bottom",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct DesktopAnchor {
    pub topology: DesktopTopology,
    pub parent: HWND,
    pub insert_after: HWND,
    pub parent_origin_x: i32,
    pub parent_origin_y: i32,
}

/// Probes the live Windows 11 desktop hierarchy and returns the right parent + Z-order anchor.
pub fn probe_desktop_anchor() -> DesktopAnchor {
    unsafe {
        let Ok(progman) = FindWindowW(w!("Progman"), None) else {
            return DesktopAnchor {
                topology: DesktopTopology::FallbackBottom,
                parent: HWND::default(),
                insert_after: HWND_BOTTOM,
                parent_origin_x: 0,
                parent_origin_y: 0,
            };
        };

        // Trigger Explorer desktop wallpaper layer creation (safe on both 23H2 and 24H2+).
        let mut _res = 0usize;
        let _ = SendMessageTimeoutW(
            progman,
            0x052C,
            WPARAM(0xD),
            LPARAM(0x1),
            SMTO_NORMAL,
            1000,
            Some(&mut _res),
        );

        let defview_in_progman = FindWindowExW(progman, None, w!("SHELLDLL_DefView"), None).ok();
        let workerw_in_progman = FindWindowExW(progman, None, w!("WorkerW"), None).ok();
        let progman_ex = GetWindowLongPtrW(progman, GWL_EXSTYLE) as u32;

        // Windows 11 24H2+ RaisedDesktop detection:
        // SHELLDLL_DefView lives directly under Progman AND either a child WorkerW exists
        // under Progman or Progman carries WS_EX_NOREDIRECTIONBITMAP.
        if let Some(defview) = defview_in_progman {
            if workerw_in_progman.is_some() || (progman_ex & WS_EX_NOREDIRECTIONBITMAP.0) != 0 {
                let mut pr = RECT::default();
                let _ = GetWindowRect(progman, &mut pr);
                return DesktopAnchor {
                    topology: DesktopTopology::RaisedDesktop,
                    parent: progman,
                    insert_after: defview, // Placed immediately below desktop icons, above WorkerW
                    parent_origin_x: pr.left,
                    parent_origin_y: pr.top,
                };
            }
        }

        // Legacy topology fallback: send classic 0x052C(0,0) and locate sibling WorkerW.
        let _ = SendMessageTimeoutW(
            progman,
            0x052C,
            WPARAM(0),
            LPARAM(0),
            SMTO_NORMAL,
            1000,
            Some(&mut _res),
        );

        let mut legacy_workerw = HWND::default();
        unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
            if FindWindowExW(hwnd, None, w!("SHELLDLL_DefView"), None).is_ok() {
                if let Ok(worker) = FindWindowExW(None, hwnd, w!("WorkerW"), None) {
                    *(lparam.0 as *mut HWND) = worker;
                    return BOOL(0);
                }
            }
            BOOL(1)
        }
        let _ = EnumWindows(
            Some(enum_proc),
            LPARAM(&mut legacy_workerw as *mut _ as isize),
        );

        if !legacy_workerw.0.is_null() {
            let mut wr = RECT::default();
            let _ = GetWindowRect(legacy_workerw, &mut wr);
            return DesktopAnchor {
                topology: DesktopTopology::LegacyWorkerW,
                parent: legacy_workerw,
                insert_after: HWND::default(),
                parent_origin_x: wr.left,
                parent_origin_y: wr.top,
            };
        }

        // Last-resort: attach under Progman if DefView exists there
        if let Some(defview) = defview_in_progman {
            let mut pr = RECT::default();
            let _ = GetWindowRect(progman, &mut pr);
            return DesktopAnchor {
                topology: DesktopTopology::RaisedDesktop,
                parent: progman,
                insert_after: defview,
                parent_origin_x: pr.left,
                parent_origin_y: pr.top,
            };
        }

        DesktopAnchor {
            topology: DesktopTopology::FallbackBottom,
            parent: HWND::default(),
            insert_after: HWND_BOTTOM,
            parent_origin_x: 0,
            parent_origin_y: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostHealth {
    Healthy,
    RepairedInPlace,
    NeedsRebuild,
}

pub struct WallpaperHostWindow {
    pub hwnd: HWND,
}

impl WallpaperHostWindow {
    pub fn create(anchor: &DesktopAnchor, monitor: &MonitorDescriptor) -> Result<Self> {
        register_host_class();

        let local_x = monitor.rect.left - anchor.parent_origin_x;
        let local_y = monitor.rect.top - anchor.parent_origin_y;
        let w = monitor.width();
        let h = monitor.height();

        unsafe {
            let hinst = GetModuleHandleW(None)?;
            let (style, ex_style, parent_opt) = match anchor.topology {
                DesktopTopology::RaisedDesktop => (
                    WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
                    // WS_EX_LAYERED + WS_EX_NOREDIRECTIONBITMAP integrates cleanly with
                    // Win11 24H2 Progman + DirectComposition without allocating GDI bitmaps.
                    WS_EX_LAYERED
                        | WS_EX_NOREDIRECTIONBITMAP
                        | WS_EX_TRANSPARENT
                        | WS_EX_NOACTIVATE
                        | WS_EX_TOOLWINDOW,
                    Some(anchor.parent),
                ),
                DesktopTopology::LegacyWorkerW => (
                    WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
                    WS_EX_NOREDIRECTIONBITMAP
                        | WS_EX_TRANSPARENT
                        | WS_EX_NOACTIVATE
                        | WS_EX_TOOLWINDOW,
                    Some(anchor.parent),
                ),
                DesktopTopology::FallbackBottom => (
                    WS_POPUP | WS_VISIBLE | WS_CLIPSIBLINGS,
                    WS_EX_NOREDIRECTIONBITMAP
                        | WS_EX_TRANSPARENT
                        | WS_EX_NOACTIVATE
                        | WS_EX_TOOLWINDOW,
                    None,
                ),
            };

            let hwnd = CreateWindowExW(
                ex_style,
                HOST_CLASS,
                w!("TinyFlow Host"),
                style,
                local_x,
                local_y,
                w,
                h,
                parent_opt.unwrap_or_default(),
                None,
                hinst,
                None,
            )?;

            // Disable Windows 11 DWM default window-open zoom/fade animations on the wallpaper host
            // so waking from Zero-VRAM Deep Sleep never triggers a brief scale jump.
            let disable_transitions: BOOL = BOOL(1);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_TRANSITIONS_FORCEDISABLED,
                &disable_transitions as *const _ as *const _,
                std::mem::size_of::<BOOL>() as u32,
            );

            if let Some(parent) = parent_opt {
                let _ = SetParent(hwnd, parent);
            }

            let z_anchor = if anchor.insert_after.0.is_null() {
                HWND_BOTTOM
            } else {
                anchor.insert_after
            };
            let _ = SetWindowPos(
                hwnd,
                z_anchor,
                local_x,
                local_y,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);

            Ok(Self { hwnd })
        }
    }

    /// Seamlessly moves and resizes an existing host window in-place when display resolution,
    /// DPI scaling, rotation, or virtual desktop origin changes (avoids recreating the player).
    pub fn reposition(&self, anchor: &DesktopAnchor, monitor: &MonitorDescriptor) {
        if self.hwnd.0.is_null() {
            return;
        }
        let local_x = monitor.rect.left - anchor.parent_origin_x;
        let local_y = monitor.rect.top - anchor.parent_origin_y;
        let w = monitor.width();
        let h = monitor.height();
        let z_anchor = if anchor.insert_after.0.is_null() {
            HWND_BOTTOM
        } else {
            anchor.insert_after
        };
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                z_anchor,
                local_x,
                local_y,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
    }

    /// Verifies window handle validity, parent ownership, visibility, screen bounds, and exact
    /// Z-order beneath `SHELLDLL_DefView`. Repairs Z-order/bounds silently in-place (zero flash)
    /// when drifted after lid open / Windows Hello unlock / Win+D, or requests rebuild if detached.
    pub fn verify_and_repair(
        &self,
        anchor: &DesktopAnchor,
        monitor: &MonitorDescriptor,
    ) -> HostHealth {
        unsafe {
            if self.hwnd.0.is_null() || !IsWindow(self.hwnd).as_bool() {
                return HostHealth::NeedsRebuild;
            }

            if matches!(
                anchor.topology,
                DesktopTopology::RaisedDesktop | DesktopTopology::LegacyWorkerW
            ) {
                if anchor.parent.0.is_null() {
                    return HostHealth::NeedsRebuild;
                }
                let parent = GetParent(self.hwnd).unwrap_or_default();
                if parent != anchor.parent {
                    return HostHealth::NeedsRebuild;
                }
            }

            let mut needs_repair = !IsWindowVisible(self.hwnd).as_bool();

            if !needs_repair {
                let mut wr = RECT::default();
                if GetWindowRect(self.hwnd, &mut wr).is_ok() {
                    if wr.left != monitor.rect.left
                        || wr.top != monitor.rect.top
                        || wr.right != monitor.rect.right
                        || wr.bottom != monitor.rect.bottom
                    {
                        needs_repair = true;
                    }
                } else {
                    needs_repair = true;
                }
            }

            // In Win11 24H2+ RaisedDesktop, verify our host sits strictly ABOVE WorkerW (directly
            // beneath SHELLDLL_DefView). Stop immediately if WorkerW appears before our host!
            if !needs_repair
                && anchor.topology == DesktopTopology::RaisedDesktop
                && !anchor.insert_after.0.is_null()
            {
                let mut cursor = GetWindow(anchor.insert_after, GW_HWNDNEXT).unwrap_or_default();
                let mut found_before_workerw = false;
                let mut cls_buf = [0u16; 32];
                for _ in 0..16 {
                    if cursor.0.is_null() {
                        break;
                    }
                    if cursor == self.hwnd {
                        found_before_workerw = true;
                        break;
                    }
                    let n = GetClassNameW(cursor, &mut cls_buf) as usize;
                    if n > 0 && String::from_utf16_lossy(&cls_buf[..n]) == "WorkerW" {
                        break;
                    }
                    cursor = GetWindow(cursor, GW_HWNDNEXT).unwrap_or_default();
                }
                if !found_before_workerw {
                    needs_repair = true;
                }
            }

            if needs_repair {
                self.reposition(anchor, monitor);
                HostHealth::RepairedInPlace
            } else {
                HostHealth::Healthy
            }
        }
    }
}

impl Drop for WallpaperHostWindow {
    fn drop(&mut self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND::default();
        }
    }
}

fn register_host_class() {
    REGISTER_ONCE.call_once(|| unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(host_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: HOST_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
    });
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
