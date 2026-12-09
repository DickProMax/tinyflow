use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, DeleteObject, GetMonitorInfoW, GetRgnBox, MonitorFromWindow, HRGN,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, NULLREGION, RGN_DIFF,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_RUNNING_D3D_FULL_SCREEN};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetForegroundWindow, GetLayeredWindowAttributes, GetWindowLongPtrW,
    GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed, GWL_EXSTYLE,
    LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
};

use crate::config::OcclusionMode;
use crate::desktop::MonitorDescriptor;

struct RgnGuard(HRGN);

impl RgnGuard {
    fn from_rect(rc: &RECT) -> Self {
        unsafe { Self(CreateRectRgn(rc.left, rc.top, rc.right, rc.bottom)) }
    }
}

impl Drop for RgnGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.0);
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct OcclusionResult {
    pub occluded: bool,
    pub any_fullscreen: bool,
    pub force_hibernate: bool,
}

pub struct AppRules<'a> {
    pub force_hibernate: &'a [String],
    pub ignore_occlusion: &'a [String],
}

/// Evaluates per-monitor occlusion using exact GDI HRGN region subtraction (`CombineRgn`),
/// respecting Win11 DWM cloaked windows, invisible resize shadows, and per-app whitelist/blacklist.
pub fn compute_per_monitor_occlusion(
    monitors: &[MonitorDescriptor],
    mode: OcclusionMode,
    ignore_hwnds: &[HWND],
    rules: &AppRules<'_>,
) -> Vec<OcclusionResult> {
    let exclusive_fs = is_exclusive_fullscreen_active(ignore_hwnds, rules.ignore_occlusion);
    if monitors.is_empty() {
        return Vec::new();
    }

    if mode == OcclusionMode::Never && rules.force_hibernate.is_empty() {
        return vec![
            OcclusionResult {
                occluded: false,
                any_fullscreen: exclusive_fs,
                force_hibernate: false,
            };
            monitors.len()
        ];
    }

    struct EvalCtx<'a> {
        monitors: &'a [MonitorDescriptor],
        regions: Vec<RgnGuard>,
        empty: Vec<bool>,
        fullscreen: Vec<bool>,
        force_hibernate: bool,
        mode: OcclusionMode,
        ignore_hwnds: &'a [HWND],
        rules: &'a AppRules<'a>,
    }

    let regions: Vec<RgnGuard> = monitors
        .iter()
        .map(|m| RgnGuard::from_rect(&m.work_rect))
        .collect();
    let count = monitors.len();

    let mut ctx = EvalCtx {
        monitors,
        regions,
        empty: vec![false; count],
        fullscreen: vec![exclusive_fs; count],
        force_hibernate: false,
        mode,
        ignore_hwnds,
        rules,
    };

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut EvalCtx<'_>);

        if ctx.force_hibernate {
            return BOOL(0);
        }
        if ctx.mode != OcclusionMode::Never
            && ctx.rules.force_hibernate.is_empty()
            && ctx.empty.iter().all(|&e| e)
        {
            return BOOL(0);
        }

        if !is_valid_occluder(hwnd, ctx.ignore_hwnds) {
            return BOOL(1);
        }

        // Per-app whitelist / force-hibernate lookup (only queries process name when rules exist).
        if !ctx.rules.force_hibernate.is_empty() || !ctx.rules.ignore_occlusion.is_empty() {
            if let Some(proc_name) = query_process_basename(hwnd) {
                if matches_rule(&proc_name, ctx.rules.force_hibernate) {
                    ctx.force_hibernate = true;
                    return BOOL(0);
                }
                if matches_rule(&proc_name, ctx.rules.ignore_occlusion) {
                    return BOOL(1);
                }
            }
        }

        if ctx.mode == OcclusionMode::Never {
            return BOOL(1);
        }

        let Some(wrect) = visible_window_rect(hwnd) else {
            return BOOL(1);
        };
        let ww = wrect.right - wrect.left;
        let wh = wrect.bottom - wrect.top;
        if ww <= 16 || wh <= 16 {
            return BOOL(1);
        }

        let zoomed = IsZoomed(hwnd).as_bool();
        let win_rgn = RgnGuard::from_rect(&wrect);

        for i in 0..ctx.monitors.len() {
            if ctx.empty[i] {
                continue;
            }
            let mon = &ctx.monitors[i];
            if !rects_intersect(&wrect, &mon.rect) {
                continue;
            }

            if wrect.left <= mon.rect.left + 2
                && wrect.top <= mon.rect.top + 2
                && wrect.right >= mon.rect.right - 2
                && wrect.bottom >= mon.rect.bottom - 2
            {
                ctx.fullscreen[i] = true;
            }

            if ctx.mode == OcclusionMode::MaximizedOnly {
                let covers_work = wrect.left <= mon.work_rect.left + 8
                    && wrect.top <= mon.work_rect.top + 8
                    && wrect.right >= mon.work_rect.right - 8
                    && wrect.bottom >= mon.work_rect.bottom - 8;
                if !zoomed && !covers_work {
                    continue;
                }
            }

            let res = CombineRgn(ctx.regions[i].0, ctx.regions[i].0, win_rgn.0, RGN_DIFF);
            if res == NULLREGION {
                ctx.empty[i] = true;
            } else {
                let mut bbox = RECT::default();
                let _ = GetRgnBox(ctx.regions[i].0, &mut bbox);
                let rem_area = ((bbox.right - bbox.left).max(0) as i64)
                    * ((bbox.bottom - bbox.top).max(0) as i64);
                let work_area = ((mon.work_rect.right - mon.work_rect.left).max(1) as i64)
                    * ((mon.work_rect.bottom - mon.work_rect.top).max(1) as i64);
                if rem_area * 40 < work_area {
                    ctx.empty[i] = true;
                }
            }
        }

        BOOL(1)
    }

    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut _ as isize));
    }

    (0..count)
        .map(|i| OcclusionResult {
            occluded: ctx.empty[i] || ctx.fullscreen[i] || ctx.force_hibernate,
            any_fullscreen: ctx.fullscreen[i] || exclusive_fs,
            force_hibernate: ctx.force_hibernate,
        })
        .collect()
}

/// Checks if Windows reports an active D3D fullscreen game or a borderless fullscreen foreground window.
pub fn is_exclusive_fullscreen_active(ignore_hwnds: &[HWND], ignore_apps: &[String]) -> bool {
    unsafe {
        if let Ok(state) = SHQueryUserNotificationState() {
            if state == QUNS_RUNNING_D3D_FULL_SCREEN {
                return true;
            }
        }

        let fg = GetForegroundWindow();
        if fg.0.is_null() || !is_valid_occluder(fg, ignore_hwnds) {
            return false;
        }
        if !ignore_apps.is_empty() {
            if let Some(name) = query_process_basename(fg) {
                if matches_rule(&name, ignore_apps) {
                    return false;
                }
            }
        }
        let Some(rc) = visible_window_rect(fg) else {
            return false;
        };
        let hmon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            return rc.left <= mi.rcMonitor.left + 1
                && rc.top <= mi.rcMonitor.top + 1
                && rc.right >= mi.rcMonitor.right - 1
                && rc.bottom >= mi.rcMonitor.bottom - 1;
        }
        false
    }
}

unsafe fn query_process_basename(hwnd: HWND) -> Option<String> {
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 {
        return None;
    }
    let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut buf = [0u16; 260];
    let mut len = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(
        handle,
        PROCESS_NAME_WIN32,
        PWSTR(buf.as_mut_ptr()),
        &mut len,
    )
    .is_ok();
    let _ = CloseHandle(handle);
    if !ok || len == 0 {
        return None;
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    full.rsplit(['\\', '/']).next().map(|s| s.to_ascii_lowercase())
}

fn matches_rule(proc_lower: &str, rules: &[String]) -> bool {
    rules.iter().any(|r| {
        let rl = r.trim();
        !rl.is_empty() && (proc_lower == rl || proc_lower.starts_with(rl))
    })
}

unsafe fn is_valid_occluder(hwnd: HWND, ignore_hwnds: &[HWND]) -> bool {
    if hwnd.0.is_null() || ignore_hwnds.iter().any(|&h| h == hwnd) {
        return false;
    }
    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return false;
    }

    let mut cloaked = 0u32;
    if DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        &mut cloaked as *mut _ as *mut _,
        std::mem::size_of::<u32>() as u32,
    )
    .is_ok()
        && cloaked != 0
    {
        return false;
    }

    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
    if (ex & WS_EX_TOOLWINDOW.0) != 0 {
        return false;
    }
    if (ex & WS_EX_LAYERED.0) != 0 {
        let mut alpha = 255u8;
        let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
        if GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)).is_ok() {
            if (flags.0 & LWA_ALPHA.0) != 0 && alpha < 245 {
                return false;
            }
        }
    }

    let mut buf = [0u16; 64];
    let len = GetClassNameW(hwnd, &mut buf) as usize;
    if len > 0 {
        let cls = String::from_utf16_lossy(&buf[..len]);
        if matches!(
            cls.as_str(),
            "Progman"
                | "WorkerW"
                | "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "Windows.UI.Core.CoreWindow"
                | "XamlExplorerHostIslandWindow"
                | "TinyFlowWallpaperHost"
                | "TinyFlowControllerWindow"
        ) {
            return false;
        }
    }

    true
}

unsafe fn visible_window_rect(hwnd: HWND) -> Option<RECT> {
    let mut rc = RECT::default();
    if DwmGetWindowAttribute(
        hwnd,
        DWMWA_EXTENDED_FRAME_BOUNDS,
        &mut rc as *mut _ as *mut _,
        std::mem::size_of::<RECT>() as u32,
    )
    .is_ok()
    {
        return Some(rc);
    }
    GetWindowRect(hwnd, &mut rc).ok().map(|_| rc)
}

fn rects_intersect(a: &RECT, b: &RECT) -> bool {
    a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
}

/// Enumerates deduplicated process basenames of currently visible user windows so the
/// Settings UI can offer one-click graphical Blacklist/Whitelist chips (zero INI editing).
pub fn enumerate_running_window_apps() -> Vec<String> {
    let mut apps: Vec<String> = Vec::new();
    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let list = &mut *(lparam.0 as *mut Vec<String>);
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut _ as *mut _,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
        {
            return BOOL(1);
        }
        if let Some(name) = query_process_basename(hwnd) {
            if !is_ignored_system_shell_proc(&name)
                && !list.iter().any(|x| x.eq_ignore_ascii_case(&name))
            {
                list.push(name);
            }
        }
        BOOL(1)
    }
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut apps as *mut _ as isize));
    }
    apps.sort();
    apps.truncate(10);
    apps
}

fn is_ignored_system_shell_proc(name: &str) -> bool {
    matches!(
        name,
        "tinyflow.exe"
            | "explorer.exe"
            | "applicationframehost.exe"
            | "textinputhost.exe"
            | "searchhost.exe"
            | "shellexperiencehost.exe"
            | "startmenuexperiencehost.exe"
            | "systemsettings.exe"
            | "lockapp.exe"
            | "dwm.exe"
    )
}
