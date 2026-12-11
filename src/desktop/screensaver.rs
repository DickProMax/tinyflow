use std::cell::RefCell;
use std::sync::Once;
use std::time::{Duration, Instant};

use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_TRANSITIONS_FORCEDISABLED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetWindowLongPtrW, PostMessageW,
    RegisterClassExW, SetCursor, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos,
    GWL_EXSTYLE, HCURSOR, HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SWP_SHOWWINDOW, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MBUTTONDOWN,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_SETCURSOR, WM_SYSKEYDOWN, WNDCLASSEXW,
    WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
};

use super::MonitorDescriptor;

const SCREENSAVER_CLASS: PCWSTR = w!("TinyFlowDynamicScreensaver");
static REGISTER_ONCE: Once = Once::new();

/// Minimum pointer travel (physical px) required to dismiss the screensaver so optical-mouse
/// micro-jitter never causes false wake-ups.
const DISMISS_MOVE_DEADZONE_PX: i32 = 16;

struct ScreensaverInputState {
    owner_hwnd: HWND,
    dismiss_msg: u32,
    armed_at: Instant,
    start_cursor: POINT,
    dismissed: bool,
}

thread_local! {
    static SS_INPUT: RefCell<Option<ScreensaverInputState>> = const { RefCell::new(None) };
}

/// Borderless topmost DirectComposition host window for the macOS-style seamless dynamic
/// screensaver. Shares the exact same GPU swapchain/timeline as the desktop wallpaper and
/// switches to `WS_EX_TRANSPARENT` immediately on exit so clicks pass through during fade-out.
pub struct ScreensaverWindow {
    pub hwnd: HWND,
}

impl ScreensaverWindow {
    pub fn create(
        monitor: &MonitorDescriptor,
        owner_ctrl_hwnd: HWND,
        dismiss_msg: u32,
    ) -> Result<Self> {
        register_screensaver_class();

        let mut start_cursor = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut start_cursor);
        }
        SS_INPUT.with(|cell| {
            *cell.borrow_mut() = Some(ScreensaverInputState {
                owner_hwnd: owner_ctrl_hwnd,
                dismiss_msg,
                armed_at: Instant::now() + Duration::from_millis(380),
                start_cursor,
                dismissed: false,
            });
        });

        unsafe {
            let hinst = GetModuleHandleW(None)?;
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                SCREENSAVER_CLASS,
                w!("TinyFlow Dynamic Screensaver"),
                WS_POPUP | WS_VISIBLE,
                monitor.rect.left,
                monitor.rect.top,
                monitor.width(),
                monitor.height(),
                None,
                None,
                hinst,
                None,
            )?;

            // Disable OS pop-in/out window transitions so our DirectComposition fade is spotless.
            let disable: i32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_TRANSITIONS_FORCEDISABLED,
                &disable as *const _ as *const _,
                std::mem::size_of::<i32>() as u32,
            );

            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                monitor.rect.left,
                monitor.rect.top,
                monitor.width(),
                monitor.height(),
                SWP_SHOWWINDOW,
            );
            let _ = SetForegroundWindow(hwnd);
            Ok(Self { hwnd })
        }
    }

    /// Makes the screensaver window immediately click-through & non-activating while the 320ms
    /// DirectComposition opacity fade-out reveals the live desktop wallpaper underneath.
    pub fn begin_click_through_exit(&self) {
        SS_INPUT.with(|cell| {
            if let Some(st) = cell.borrow_mut().as_mut() {
                st.dismissed = true;
            }
        });
        unsafe {
            let cur_ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            let next_ex =
                cur_ex | (WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0) as isize;
            let _ = SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, next_ex);
            let _ = SetWindowPos(
                self.hwnd,
                HWND::default(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

impl Drop for ScreensaverWindow {
    fn drop(&mut self) {
        SS_INPUT.with(|cell| {
            *cell.borrow_mut() = None;
        });
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

fn register_screensaver_class() {
    REGISTER_ONCE.call_once(|| unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(screensaver_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: SCREENSAVER_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
    });
}

fn trigger_dismiss() {
    SS_INPUT.with(|cell| {
        if let Some(st) = cell.borrow_mut().as_mut() {
            if st.dismissed || Instant::now() < st.armed_at {
                return;
            }
            st.dismissed = true;
            if !st.owner_hwnd.0.is_null() && st.dismiss_msg != 0 {
                unsafe {
                    let _ = PostMessageW(st.owner_hwnd, st.dismiss_msg, WPARAM(0), LPARAM(0));
                }
            }
        }
    });
}

unsafe extern "system" fn screensaver_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SETCURSOR => {
            let hide = SS_INPUT.with(|cell| {
                cell.borrow()
                    .as_ref()
                    .is_some_and(|st| !st.dismissed)
            });
            if hide {
                SetCursor(HCURSOR::default());
                LRESULT(1)
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN
        | WM_MOUSEWHEEL => {
            trigger_dismiss();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let mut cur = POINT::default();
            if GetCursorPos(&mut cur).is_ok() {
                let should_dismiss = SS_INPUT.with(|cell| {
                    let guard = cell.borrow();
                    let Some(st) = guard.as_ref() else {
                        return false;
                    };
                    if st.dismissed || Instant::now() < st.armed_at {
                        return false;
                    }
                    let dx = (cur.x - st.start_cursor.x).abs();
                    let dy = (cur.y - st.start_cursor.y).abs();
                    dx >= DISMISS_MOVE_DEADZONE_PX || dy >= DISMISS_MOVE_DEADZONE_PX
                });
                if should_dismiss {
                    trigger_dismiss();
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
