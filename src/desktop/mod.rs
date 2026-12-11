pub mod host;
pub mod screensaver;
pub mod static_wall;

use windows::Win32::Foundation::{BOOL, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromPoint, HDC, HMONITOR, MONITORINFO,
    MONITORINFOEXW, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

#[derive(Debug, Clone)]
pub struct MonitorDescriptor {
    pub device_name: String,
    pub rect: RECT,
    pub work_rect: RECT,
    pub dpi: u32,
}

impl MonitorDescriptor {
    pub fn width(&self) -> i32 {
        (self.rect.right - self.rect.left).max(1)
    }

    pub fn height(&self) -> i32 {
        (self.rect.bottom - self.rect.top).max(1)
    }
}

unsafe fn query_monitor_descriptor(hmon: HMONITOR) -> Option<(MonitorDescriptor, bool)> {
    if hmon.0.is_null() {
        return None;
    }
    let mut info = MONITORINFOEXW {
        monitorInfo: MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFOEXW>() as u32,
            ..Default::default()
        },
        ..Default::default()
    };
    if !GetMonitorInfoW(hmon, &mut info.monitorInfo as *mut MONITORINFO).as_bool() {
        return None;
    }
    let len = info
        .szDevice
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(info.szDevice.len());
    let device_name = String::from_utf16_lossy(&info.szDevice[..len]);
    let mut dpi_x = 96u32;
    let mut dpi_y = 96u32;
    let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
    let is_primary = (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0;

    Some((
        MonitorDescriptor {
            device_name,
            rect: info.monitorInfo.rcMonitor,
            work_rect: info.monitorInfo.rcWork,
            dpi: dpi_x.max(96),
        },
        is_primary,
    ))
}

/// Queries ONLY the primary Windows display (`O(1)` via `MonitorFromPoint(MONITOR_DEFAULTTOPRIMARY)`,
/// zero secondary-monitor enumeration Vec allocation).
pub fn primary_monitor() -> Option<MonitorDescriptor> {
    unsafe {
        let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        if let Some((desc, is_primary)) = query_monitor_descriptor(hmon) {
            if is_primary {
                return Some(desc);
            }
        }

        // Fallback scan if `(0, 0)` did not directly hit `MONITORINFOF_PRIMARY`
        let mut found: Option<MonitorDescriptor> = None;
        unsafe extern "system" fn callback(
            hmon: HMONITOR,
            _hdc: HDC,
            _rc: *mut RECT,
            data: LPARAM,
        ) -> BOOL {
            let slot = &mut *(data.0 as *mut Option<MonitorDescriptor>);
            if let Some((desc, is_primary)) = query_monitor_descriptor(hmon) {
                if is_primary {
                    *slot = Some(desc);
                    return BOOL(0);
                }
                if slot.is_none() {
                    *slot = Some(desc);
                }
            }
            BOOL(1)
        }
        let _ = EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(callback),
            LPARAM(&mut found as *mut _ as isize),
        );
        found
    }
}
