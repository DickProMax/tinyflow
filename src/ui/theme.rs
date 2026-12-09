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

/// TinyFlow Hydro-Fluent palette harmonized directly with the Edge-inspired flowing-water icon
/// (Deep Sapphire `#094BA4` -> Fluent Azure `#0EA5E9` -> Luminous Aqua-Mint `#20D4B8 / #52E6B8`).
#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub dark: bool,
    pub bg_wash_top: D2D1_COLOR_F,
    pub bg_wash_mid: D2D1_COLOR_F,
    pub header_bg: D2D1_COLOR_F,
    pub status_bg: D2D1_COLOR_F,
    pub card_bg: D2D1_COLOR_F,
    pub card_hover: D2D1_COLOR_F,
    pub card_border: D2D1_COLOR_F,
    pub glass_rim: D2D1_COLOR_F,
    pub nav_hover: D2D1_COLOR_F,
    pub text_primary: D2D1_COLOR_F,
    pub text_secondary: D2D1_COLOR_F,
    pub accent: D2D1_COLOR_F,
    pub accent_start: D2D1_COLOR_F,
    pub accent_end: D2D1_COLOR_F,
    pub accent_hover_start: D2D1_COLOR_F,
    pub accent_hover_end: D2D1_COLOR_F,
    pub accent_text: D2D1_COLOR_F,
    pub mint_start: D2D1_COLOR_F,
    pub mint_end: D2D1_COLOR_F,
    pub mint_soft: D2D1_COLOR_F,
    pub mint_border: D2D1_COLOR_F,
    pub mint_text: D2D1_COLOR_F,
    pub mint_on_fill: D2D1_COLOR_F,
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
        if is_system_dark_mode() {
            Self::dark_palette()
        } else {
            Self::light_palette()
        }
    }

    pub fn dark_palette() -> Self {
        Self {
            dark: true,
            bg_wash_top: rgba(12, 126, 218, 0.11),
            bg_wash_mid: rgba(32, 212, 184, 0.035),
            header_bg: rgba(8, 22, 38, 0.44),
            status_bg: rgba(7, 18, 32, 0.52),
            card_bg: rgba(14, 28, 46, 0.56),
            card_hover: rgba(22, 43, 68, 0.72),
            card_border: rgba(125, 211, 252, 0.15),
            glass_rim: rgba(186, 240, 255, 0.16),
            nav_hover: rgba(125, 211, 252, 0.09),
            text_primary: rgba(240, 248, 254, 0.97),
            text_secondary: rgba(162, 194, 222, 0.82),
            accent: rgba(56, 214, 232, 1.0),
            accent_start: rgba(14, 165, 233, 1.0),
            accent_end: rgba(32, 212, 184, 1.0),
            accent_hover_start: rgba(56, 189, 248, 1.0),
            accent_hover_end: rgba(82, 230, 184, 1.0),
            accent_text: rgba(4, 24, 42, 1.0),
            mint_start: rgba(6, 182, 212, 1.0),
            mint_end: rgba(52, 218, 182, 1.0),
            mint_soft: rgba(32, 212, 184, 0.14),
            mint_border: rgba(82, 230, 184, 0.62),
            mint_text: rgba(110, 240, 212, 1.0),
            mint_on_fill: rgba(4, 24, 42, 1.0),
            control_bg: rgba(148, 214, 255, 0.08),
            control_border: rgba(125, 211, 252, 0.19),
            divider: rgba(125, 211, 252, 0.11),
            status_active: rgba(52, 218, 152, 1.0),
            status_eco: rgba(251, 191, 36, 1.0),
            status_paused: rgba(56, 189, 248, 1.0),
            status_hibernated: rgba(167, 139, 250, 1.0),
            danger: rgba(251, 113, 133, 1.0),
        }
    }

    pub fn light_palette() -> Self {
        Self {
            dark: false,
            bg_wash_top: rgba(14, 165, 233, 0.09),
            bg_wash_mid: rgba(32, 212, 184, 0.04),
            header_bg: rgba(244, 251, 255, 0.72),
            status_bg: rgba(240, 249, 255, 0.78),
            card_bg: rgba(255, 255, 255, 0.80),
            card_hover: rgba(240, 250, 255, 0.95),
            card_border: rgba(12, 116, 182, 0.14),
            glass_rim: rgba(255, 255, 255, 0.92),
            nav_hover: rgba(14, 132, 206, 0.075),
            text_primary: rgba(11, 29, 48, 0.96),
            text_secondary: rgba(62, 92, 120, 0.86),
            accent: rgba(6, 112, 190, 1.0),
            accent_start: rgba(9, 84, 176, 1.0),
            accent_end: rgba(10, 122, 144, 1.0),
            accent_hover_start: rgba(11, 98, 198, 1.0),
            accent_hover_end: rgba(12, 138, 158, 1.0),
            accent_text: rgba(255, 255, 255, 1.0),
            mint_start: rgba(4, 114, 164, 1.0),
            mint_end: rgba(11, 130, 120, 1.0),
            mint_soft: rgba(13, 148, 136, 0.10),
            mint_border: rgba(13, 148, 136, 0.52),
            mint_text: rgba(11, 118, 110, 1.0),
            mint_on_fill: rgba(255, 255, 255, 1.0),
            control_bg: rgba(10, 114, 194, 0.055),
            control_border: rgba(12, 116, 182, 0.19),
            divider: rgba(12, 116, 182, 0.11),
            status_active: rgba(16, 152, 92, 1.0),
            status_eco: rgba(217, 119, 6, 1.0),
            status_paused: rgba(2, 132, 199, 1.0),
            status_hibernated: rgba(124, 58, 237, 1.0),
            danger: rgba(220, 38, 38, 1.0),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn rel_luminance(c: D2D1_COLOR_F) -> f32 {
        fn lin(v: f32) -> f32 {
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
    }

    fn contrast_ratio(a: D2D1_COLOR_F, b: D2D1_COLOR_F) -> f32 {
        let l1 = rel_luminance(a);
        let l2 = rel_luminance(b);
        let (hi, lo) = if l1 > l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn hydro_fluent_palettes_meet_wcag_aa_contrast_on_accent_and_mint_pills() {
        for p in [ThemePalette::dark_palette(), ThemePalette::light_palette()] {
            let c_start = contrast_ratio(p.accent_text, p.accent_start);
            let c_end = contrast_ratio(p.accent_text, p.accent_end);
            assert!(
                c_start >= 4.5 && c_end >= 4.5,
                "accent pill contrast too low (dark={}): start={c_start:.2}, end={c_end:.2}",
                p.dark
            );
            let m_start = contrast_ratio(p.mint_on_fill, p.mint_start);
            let m_end = contrast_ratio(p.mint_on_fill, p.mint_end);
            assert!(
                m_start >= 4.5 && m_end >= 4.5,
                "mint pill contrast too low (dark={}): start={m_start:.2}, end={m_end:.2}",
                p.dark
            );
        }
    }
}
