pub mod host;
pub mod static_wall;

use windows::Win32::Foundation::{BOOL, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

#[derive(Debug, Clone)]
pub struct MonitorDescriptor {
    pub index: usize,
    pub _hmonitor: isize,
    pub device_name: String,
    pub rect: RECT,
    pub work_rect: RECT,
    pub is_primary: bool,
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

pub fn enumerate_monitors() -> Vec<MonitorDescriptor> {
    let mut list: Vec<MonitorDescriptor> = Vec::new();
    unsafe extern "system" fn callback(
        hmon: HMONITOR,
        _hdc: HDC,
        _rc: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let out = &mut *(data.0 as *mut Vec<MonitorDescriptor>);
        let mut info = MONITORINFOEXW {
            monitorInfo: MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFOEXW>() as u32,
                ..Default::default()
            },
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut info.monitorInfo as *mut MONITORINFO).as_bool() {
            let len = info
                .szDevice
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(info.szDevice.len());
            let device_name = String::from_utf16_lossy(&info.szDevice[..len]);
            let mut dpi_x = 96u32;
            let mut dpi_y = 96u32;
            let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);

            out.push(MonitorDescriptor {
                index: out.len(),
                _hmonitor: hmon.0 as isize,
                device_name,
                rect: info.monitorInfo.rcMonitor,
                work_rect: info.monitorInfo.rcWork,
                is_primary: (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0,
                dpi: dpi_x.max(96),
            });
        }
        BOOL(1)
    }

    unsafe {
        let _ = EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(callback),
            LPARAM(&mut list as *mut _ as isize),
        );
    }

    // Sort primary monitor first, then left-to-right, top-to-bottom for deterministic UX
    list.sort_by(|a, b| {
        b.is_primary
            .cmp(&a.is_primary)
            .then_with(|| a.rect.left.cmp(&b.rect.left))
            .then_with(|| a.rect.top.cmp(&b.rect.top))
    });
    for (idx, m) in list.iter_mut().enumerate() {
        m.index = idx;
    }
    list
}
