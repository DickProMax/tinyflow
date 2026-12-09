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

use crate::config::UiThemeStyle;

/// TinyFlow multi-stop chromatic theme palette supporting:
/// - `UiThemeStyle::Warm`: Gemini-inspired warm sunset prism (Rose-Coral -> Sunset Peach -> Honey Gold
///   with Orchid-Rose accents over warm obsidian / warm porcelain Mica glass).
/// - `UiThemeStyle::Ocean`: Cool Edge-inspired flowing-water glass (Sapphire -> Azure -> Aqua-Mint).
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
    pub accent_mid: D2D1_COLOR_F,
    pub accent_end: D2D1_COLOR_F,
    pub accent_hover_start: D2D1_COLOR_F,
    pub accent_hover_mid: D2D1_COLOR_F,
    pub accent_hover_end: D2D1_COLOR_F,
    pub accent_text: D2D1_COLOR_F,
    pub mint_start: D2D1_COLOR_F,
    pub mint_mid: D2D1_COLOR_F,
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
    pub fn from_system_with_style(style: UiThemeStyle) -> Self {
        let dark = is_system_dark_mode();
        match (style, dark) {
            (UiThemeStyle::Warm, true) => Self::warm_dark_palette(),
            (UiThemeStyle::Warm, false) => Self::warm_light_palette(),
            (UiThemeStyle::Ocean, true) => Self::ocean_dark_palette(),
            (UiThemeStyle::Ocean, false) => Self::ocean_light_palette(),
        }
    }

    /// Gemini-inspired warm sunset prism over warm obsidian velvet Mica (Dark Mode).
    /// Primary 3-stop silk gradient: Coral-Rose (#F4729A) -> Sunset Peach (#FB9252) -> Honey Gold (#FCD34D).
    /// Secondary 3-stop prism: Orchid Lavender (#C084FC) -> Warm Rose (#F472B6) -> Apricot (#FBA15B).
    pub fn warm_dark_palette() -> Self {
        Self {
            dark: true,
            bg_wash_top: rgba(232, 82, 138, 0.13),
            bg_wash_mid: rgba(251, 146, 60, 0.055),
            header_bg: rgba(30, 19, 28, 0.48),
            status_bg: rgba(24, 16, 24, 0.56),
            card_bg: rgba(36, 25, 34, 0.58),
            card_hover: rgba(52, 36, 48, 0.74),
            card_border: rgba(255, 198, 168, 0.16),
            glass_rim: rgba(255, 224, 196, 0.19),
            nav_hover: rgba(251, 168, 134, 0.10),
            text_primary: rgba(254, 248, 243, 0.97),
            text_secondary: rgba(220, 194, 184, 0.84),
            accent: rgba(251, 154, 98, 1.0),
            accent_start: rgba(244, 114, 154, 1.0),
            accent_mid: rgba(251, 146, 82, 1.0),
            accent_end: rgba(252, 211, 77, 1.0),
            accent_hover_start: rgba(249, 138, 172, 1.0),
            accent_hover_mid: rgba(253, 168, 108, 1.0),
            accent_hover_end: rgba(253, 224, 108, 1.0),
            accent_text: rgba(34, 12, 20, 1.0),
            mint_start: rgba(196, 132, 252, 1.0),
            mint_mid: rgba(244, 114, 182, 1.0),
            mint_end: rgba(251, 162, 92, 1.0),
            mint_soft: rgba(244, 114, 164, 0.15),
            mint_border: rgba(251, 166, 124, 0.66),
            mint_text: rgba(253, 196, 148, 1.0),
            mint_on_fill: rgba(34, 12, 20, 1.0),
            control_bg: rgba(255, 204, 178, 0.085),
            control_border: rgba(255, 196, 166, 0.20),
            divider: rgba(255, 198, 170, 0.12),
            status_active: rgba(251, 191, 36, 1.0),
            status_eco: rgba(251, 146, 60, 1.0),
            status_paused: rgba(244, 114, 182, 1.0),
            status_hibernated: rgba(192, 132, 252, 1.0),
            danger: rgba(251, 113, 133, 1.0),
        }
    }

    /// Gemini-inspired warm porcelain silk over Light Mica (Light Mode).
    /// Primary 3-stop jewel gradient: Berry Rose (#B82964) -> Sunset Coral (#C84628) -> Burnished Amber (#B45D08).
    /// Secondary 3-stop prism: Gemini Orchid (#7C3AED) -> Berry Rose (#B82E6C) -> Warm Terracotta (#C24926).
    pub fn warm_light_palette() -> Self {
        Self {
            dark: false,
            bg_wash_top: rgba(236, 72, 153, 0.085),
            bg_wash_mid: rgba(249, 115, 22, 0.055),
            header_bg: rgba(255, 249, 245, 0.76),
            status_bg: rgba(255, 246, 240, 0.82),
            card_bg: rgba(255, 253, 250, 0.84),
            card_hover: rgba(255, 245, 238, 0.96),
            card_border: rgba(190, 92, 74, 0.16),
            glass_rim: rgba(255, 255, 255, 0.94),
            nav_hover: rgba(214, 88, 68, 0.08),
            text_primary: rgba(42, 20, 24, 0.96),
            text_secondary: rgba(116, 80, 74, 0.86),
            accent: rgba(194, 62, 68, 1.0),
            accent_start: rgba(182, 40, 102, 1.0),
            accent_mid: rgba(198, 68, 42, 1.0),
            accent_end: rgba(176, 90, 10, 1.0),
            accent_hover_start: rgba(198, 48, 114, 1.0),
            accent_hover_mid: rgba(214, 78, 48, 1.0),
            accent_hover_end: rgba(192, 102, 14, 1.0),
            accent_text: rgba(255, 255, 255, 1.0),
            mint_start: rgba(122, 56, 224, 1.0),
            mint_mid: rgba(182, 42, 106, 1.0),
            mint_end: rgba(192, 72, 38, 1.0),
            mint_soft: rgba(198, 68, 82, 0.10),
            mint_border: rgba(198, 72, 76, 0.52),
            mint_text: rgba(158, 42, 66, 1.0),
            mint_on_fill: rgba(255, 255, 255, 1.0),
            control_bg: rgba(186, 76, 58, 0.06),
            control_border: rgba(186, 84, 66, 0.20),
            divider: rgba(186, 84, 66, 0.12),
            status_active: rgba(217, 119, 6, 1.0),
            status_eco: rgba(234, 88, 12, 1.0),
            status_paused: rgba(190, 24, 93, 1.0),
            status_hibernated: rgba(124, 58, 237, 1.0),
            danger: rgba(220, 38, 38, 1.0),
        }
    }

    pub fn ocean_dark_palette() -> Self {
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
            accent_mid: rgba(16, 192, 216, 1.0),
            accent_end: rgba(32, 212, 184, 1.0),
            accent_hover_start: rgba(56, 189, 248, 1.0),
            accent_hover_mid: rgba(64, 212, 224, 1.0),
            accent_hover_end: rgba(82, 230, 184, 1.0),
            accent_text: rgba(4, 24, 42, 1.0),
            mint_start: rgba(6, 182, 212, 1.0),
            mint_mid: rgba(24, 202, 198, 1.0),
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

    pub fn ocean_light_palette() -> Self {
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
            accent_mid: rgba(8, 106, 164, 1.0),
            accent_end: rgba(10, 122, 144, 1.0),
            accent_hover_start: rgba(11, 98, 198, 1.0),
            accent_hover_mid: rgba(10, 120, 180, 1.0),
            accent_hover_end: rgba(12, 138, 158, 1.0),
            accent_text: rgba(255, 255, 255, 1.0),
            mint_start: rgba(4, 114, 164, 1.0),
            mint_mid: rgba(7, 122, 142, 1.0),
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
    fn all_theme_palettes_meet_wcag_aa_contrast_across_all_three_gradient_stops() {
        let cases = [
            ("warm_dark", ThemePalette::warm_dark_palette()),
            ("warm_light", ThemePalette::warm_light_palette()),
            ("ocean_dark", ThemePalette::ocean_dark_palette()),
            ("ocean_light", ThemePalette::ocean_light_palette()),
        ];
        for (name, p) in cases {
            for (stop_lbl, col) in [
                ("accent_start", p.accent_start),
                ("accent_mid", p.accent_mid),
                ("accent_end", p.accent_end),
            ] {
                let c = contrast_ratio(p.accent_text, col);
                assert!(
                    c >= 4.5,
                    "{name} {stop_lbl} contrast too low: {c:.2}"
                );
            }
            for (stop_lbl, col) in [
                ("mint_start", p.mint_start),
                ("mint_mid", p.mint_mid),
                ("mint_end", p.mint_end),
            ] {
                let c = contrast_ratio(p.mint_on_fill, col);
                assert!(
                    c >= 4.5,
                    "{name} {stop_lbl} contrast too low: {c:.2}"
                );
            }
        }
    }
}
