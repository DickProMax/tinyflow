use windows::core::w;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMSBT_MAINWINDOW, DWMWCP_ROUND,
    DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
};
use windows::Win32::UI::Controls::MARGINS;

#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub dark: bool,
    pub card_bg: D2D1_COLOR_F,
    pub card_hover: D2D1_COLOR_F,
    pub card_border: D2D1_COLOR_F,
    pub nav_selected: D2D1_COLOR_F,
    pub nav_hover: D2D1_COLOR_F,
    pub text_primary: D2D1_COLOR_F,
    pub text_secondary: D2D1_COLOR_F,
    pub accent: D2D1_COLOR_F,
    pub accent_hover: D2D1_COLOR_F,
    pub accent_text: D2D1_COLOR_F,
    pub control_bg: D2D1_COLOR_F,
    pub control_border: D2D1_COLOR_F,
    pub divider: D2D1_COLOR_F,
    pub status_active: D2D1_COLOR_F,
    pub status_eco: D2D1_COLOR_F,
    pub status_paused: D2D1_COLOR_F,
    pub status_hibernated: D2D1_COLOR_F,
    pub danger: D2D1_COLOR_F,
}

impl ThemePalette {
    pub fn from_system() -> Self {
        let dark = is_system_dark_mode();
        let accent = read_system_accent_color(dark);
        let accent_hover = D2D1_COLOR_F {
            r: (accent.r * 1.12).min(1.0),
            g: (accent.g * 1.12).min(1.0),
            b: (accent.b * 1.12).min(1.0),
            a: 1.0,
        };

        if dark {
            Self {
                dark: true,
                card_bg: rgba(255, 255, 255, 0.055),
                card_hover: rgba(255, 255, 255, 0.09),
                card_border: rgba(255, 255, 255, 0.09),
                nav_selected: rgba(255, 255, 255, 0.085),
                nav_hover: rgba(255, 255, 255, 0.05),
                text_primary: rgba(246, 248, 252, 0.96),
                text_secondary: rgba(196, 206, 220, 0.72),
                accent,
                accent_hover,
                accent_text: rgba(12, 16, 22, 1.0),
                control_bg: rgba(255, 255, 255, 0.065),
                control_border: rgba(255, 255, 255, 0.14),
                divider: rgba(255, 255, 255, 0.08),
                status_active: rgba(74, 222, 128, 1.0),
                status_eco: rgba(251, 191, 36, 1.0),
                status_paused: rgba(96, 165, 250, 1.0),
                status_hibernated: rgba(192, 132, 252, 1.0),
                danger: rgba(248, 113, 113, 1.0),
            }
        } else {
            Self {
                dark: false,
                card_bg: rgba(255, 255, 255, 0.72),
                card_hover: rgba(255, 255, 255, 0.88),
                card_border: rgba(0, 0, 0, 0.08),
                nav_selected: rgba(0, 0, 0, 0.065),
                nav_hover: rgba(0, 0, 0, 0.038),
                text_primary: rgba(20, 24, 31, 0.95),
                text_secondary: rgba(72, 82, 98, 0.78),
                accent,
                accent_hover,
                accent_text: rgba(255, 255, 255, 1.0),
                control_bg: rgba(0, 0, 0, 0.045),
                control_border: rgba(0, 0, 0, 0.14),
                divider: rgba(0, 0, 0, 0.08),
                status_active: rgba(22, 163, 74, 1.0),
                status_eco: rgba(217, 119, 6, 1.0),
                status_paused: rgba(37, 99, 235, 1.0),
                status_hibernated: rgba(147, 51, 234, 1.0),
                danger: rgba(220, 38, 38, 1.0),
            }
        }
    }
}

pub fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

pub fn apply_win11_mica(hwnd: HWND, dark: bool) {
    unsafe {
        let dark_val: i32 = if dark { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_val as *const _ as *const _,
            std::mem::size_of::<i32>() as u32,
        );

        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const _,
            std::mem::size_of_val(&corner) as u32,
        );

        let backdrop = DWMSBT_MAINWINDOW;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop as *const _ as *const _,
            std::mem::size_of_val(&backdrop) as u32,
        );

        // Extend DWM sheet of glass across the entire client area so transparent Direct2D reveals Mica.
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
    }
}

pub fn is_system_dark_mode() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return true;
        }
        let mut val = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        let ok = RegQueryValueExW(
            hkey,
            w!("AppsUseLightTheme"),
            None,
            None,
            Some(&mut val as *mut _ as *mut u8),
            Some(&mut size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if ok { val == 0 } else { true }
    }
}

fn read_system_accent_color(dark: bool) -> D2D1_COLOR_F {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\DWM"),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_ok()
        {
            let mut abgr = 0u32;
            let mut size = std::mem::size_of::<u32>() as u32;
            let ok = RegQueryValueExW(
                hkey,
                w!("AccentColor"),
                None,
                None,
                Some(&mut abgr as *mut _ as *mut u8),
                Some(&mut size),
            )
            .is_ok();
            let _ = RegCloseKey(hkey);
            if ok && abgr != 0 {
                let r = (abgr & 0xFF) as f32 / 255.0;
                let g = ((abgr >> 8) & 0xFF) as f32 / 255.0;
                let b = ((abgr >> 16) & 0xFF) as f32 / 255.0;
                // Slightly brighten dark accent colors on dark Mica for crisp contrast
                if dark {
                    return D2D1_COLOR_F {
                        r: (r * 0.75 + 0.25).min(1.0),
                        g: (g * 0.75 + 0.25).min(1.0),
                        b: (b * 0.75 + 0.25).min(1.0),
                        a: 1.0,
                    };
                }
                return D2D1_COLOR_F { r, g, b, a: 1.0 };
            }
        }
    }
    if dark {
        rgba(56, 189, 248, 1.0)
    } else {
        rgba(0, 120, 212, 1.0)
    }
}
