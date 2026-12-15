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

use crate::config::{CustomThemeMode, CustomThemeSpec, UiThemeStyle};

/// TinyFlow multi-theme palette supporting 4 user-selectable visual styles:
/// - `UiThemeStyle::Win11`: Windows 11 Fluent 2 layout styled with Antigravity's signature
///   Obsidian Graphite (Dark) / Cool Alabaster Porcelain (Light) + Cobalt/Periwinkle Blue palette.
/// - `UiThemeStyle::Warm`: Gemini-inspired warm sunset 3-stop prism (Rose -> Peach -> Gold).
/// - `UiThemeStyle::Ocean`: Edge-inspired cool flowing-water glass (Sapphire -> Azure -> Aqua-Mint).
/// - `UiThemeStyle::Custom`: User-customizable accent + surface tint + dark/light mode over Win11 Mica.
#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub dark: bool,
    /// When true, renders subtle atmospheric mist + flowing S-wave ribbons behind the header.
    /// Disabled on `Win11` native theme for pure stock Windows 11 Settings cleanliness.
    pub ambient_waves: bool,
    pub bg_wash_top: D2D1_COLOR_F,
    pub bg_wash_mid: D2D1_COLOR_F,
    pub header_bg: D2D1_COLOR_F,
    pub layer_bg: D2D1_COLOR_F,
    pub layer_border: D2D1_COLOR_F,
    pub status_bg: D2D1_COLOR_F,
    pub card_bg: D2D1_COLOR_F,
    pub card_hover: D2D1_COLOR_F,
    pub card_border: D2D1_COLOR_F,
    pub glass_rim: D2D1_COLOR_F,
    pub nav_hover: D2D1_COLOR_F,
    pub nav_pressed: D2D1_COLOR_F,
    pub text_primary: D2D1_COLOR_F,
    pub text_secondary: D2D1_COLOR_F,
    pub text_tertiary: D2D1_COLOR_F,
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
    pub control_hover: D2D1_COLOR_F,
    pub control_pressed: D2D1_COLOR_F,
    pub control_border: D2D1_COLOR_F,
    pub control_border_top: D2D1_COLOR_F,
    pub control_border_bottom: D2D1_COLOR_F,
    pub control_strong_border: D2D1_COLOR_F,
    pub seg_track_bg: D2D1_COLOR_F,
    pub seg_pill_bg: D2D1_COLOR_F,
    pub seg_pill_border_top: D2D1_COLOR_F,
    pub seg_pill_border_bottom: D2D1_COLOR_F,
    pub divider: D2D1_COLOR_F,
    pub status_active: D2D1_COLOR_F,
    pub status_eco: D2D1_COLOR_F,
    pub status_paused: D2D1_COLOR_F,
    pub status_hibernated: D2D1_COLOR_F,
    pub danger: D2D1_COLOR_F,
}

impl ThemePalette {
    pub fn from_config(style: UiThemeStyle, custom: CustomThemeSpec) -> Self {
        let dark = match style {
            UiThemeStyle::Custom => match custom.mode {
                CustomThemeMode::Auto => is_system_dark_mode(),
                CustomThemeMode::Dark => true,
                CustomThemeMode::Light => false,
            },
            _ => is_system_dark_mode(),
        };
        match (style, dark) {
            (UiThemeStyle::Warm, true) => Self::warm_dark_palette(),
            (UiThemeStyle::Warm, false) => Self::warm_light_palette(),
            (UiThemeStyle::Ocean, true) => Self::ocean_dark_palette(),
            (UiThemeStyle::Ocean, false) => Self::ocean_light_palette(),
            (UiThemeStyle::Win11, true) => Self::win11_dark_palette(),
            (UiThemeStyle::Win11, false) => Self::win11_light_palette(),
            (UiThemeStyle::Custom, d) => Self::custom_palette(d, custom.accent_rgb, custom.surface_rgb),
        }
    }

    /// Generates a WCAG-AA-verified Fluent 2 Mica palette from arbitrary RGB accent & surface hex colors.
    pub fn custom_palette(dark: bool, accent_rgb: u32, surface_rgb: u32) -> Self {
        let accent = rgb_u32(accent_rgb, 1.0);
        let sr = ((surface_rgb >> 16) & 0xFF) as f32 / 255.0;
        let sg = ((surface_rgb >> 8) & 0xFF) as f32 / 255.0;
        let sb = (surface_rgb & 0xFF) as f32 / 255.0;

        let hover = if dark {
            D2D1_COLOR_F {
                r: (accent.r * 0.90 + 0.10).min(1.0),
                g: (accent.g * 0.90 + 0.10).min(1.0),
                b: (accent.b * 0.90 + 0.10).min(1.0),
                a: 1.0,
            }
        } else {
            D2D1_COLOR_F {
                r: (accent.r * 0.88).clamp(0.0, 1.0),
                g: (accent.g * 0.88).clamp(0.0, 1.0),
                b: (accent.b * 0.88).clamp(0.0, 1.0),
                a: 1.0,
            }
        };
        let text_accent = if dark {
            D2D1_COLOR_F {
                r: (accent.r * 0.78 + 0.22).min(1.0),
                g: (accent.g * 0.78 + 0.22).min(1.0),
                b: (accent.b * 0.78 + 0.22).min(1.0),
                a: 1.0,
            }
        } else {
            D2D1_COLOR_F {
                r: (accent.r * 0.78).clamp(0.0, 1.0),
                g: (accent.g * 0.78).clamp(0.0, 1.0),
                b: (accent.b * 0.78).clamp(0.0, 1.0),
                a: 1.0,
            }
        };
        let on_accent = best_contrast_text(accent);
        let soft = D2D1_COLOR_F {
            a: if dark { 0.15 } else { 0.10 },
            ..accent
        };
        let border = D2D1_COLOR_F {
            a: if dark { 0.58 } else { 0.48 },
            ..accent
        };

        if dark {
            let br = (0.085 * 0.62 + sr * 0.38).min(0.24);
            let bg = (0.088 * 0.62 + sg * 0.38).min(0.24);
            let bb = (0.098 * 0.62 + sb * 0.38).min(0.24);
            let tone = |delta: f32, max_c: f32, a: f32| D2D1_COLOR_F {
                r: (br + delta).clamp(0.0, max_c),
                g: (bg + delta).clamp(0.0, max_c),
                b: (bb + delta).clamp(0.0, max_c),
                a,
            };
            let mul = |k: f32, a: f32| D2D1_COLOR_F {
                r: (br * k).clamp(0.0, 0.24),
                g: (bg * k).clamp(0.0, 0.24),
                b: (bb * k).clamp(0.0, 0.24),
                a,
            };
            Self {
                dark: true,
                ambient_waves: false,
                bg_wash_top: rgba(0, 0, 0, 0.0),
                bg_wash_mid: rgba(0, 0, 0, 0.0),
                header_bg: mul(0.78, 0.34),
                layer_bg: tone(0.0, 0.24, 0.64),
                layer_border: rgba(255, 255, 255, 0.072),
                status_bg: mul(0.82, 0.72),
                card_bg: tone(0.045, 0.29, 0.70),
                card_hover: tone(0.085, 0.35, 0.84),
                card_border: rgba(255, 255, 255, 0.082),
                glass_rim: rgba(255, 255, 255, 0.055),
                nav_hover: D2D1_COLOR_F { a: 0.095, ..accent },
                nav_pressed: D2D1_COLOR_F { a: 0.058, ..accent },
                text_primary: rgba(241, 243, 246, 0.98),
                text_secondary: rgba(176, 184, 198, 0.88),
                text_tertiary: rgba(132, 140, 156, 0.68),
                accent,
                accent_start: accent,
                accent_mid: accent,
                accent_end: accent,
                accent_hover_start: hover,
                accent_hover_mid: hover,
                accent_hover_end: hover,
                accent_text: on_accent,
                mint_start: accent,
                mint_mid: accent,
                mint_end: accent,
                mint_soft: soft,
                mint_border: border,
                mint_text: text_accent,
                mint_on_fill: on_accent,
                control_bg: tone(0.075, 0.34, 0.72),
                control_hover: tone(0.12, 0.40, 0.86),
                control_pressed: tone(0.025, 0.26, 0.78),
                control_border: rgba(255, 255, 255, 0.098),
                control_border_top: rgba(255, 255, 255, 0.128),
                control_border_bottom: rgba(0, 0, 0, 0.28),
                control_strong_border: rgba(170, 178, 192, 0.56),
                seg_track_bg: mul(0.65, 0.60),
                seg_pill_bg: tone(0.10, 0.38, 0.90),
                seg_pill_border_top: rgba(255, 255, 255, 0.128),
                seg_pill_border_bottom: rgba(0, 0, 0, 0.30),
                divider: rgba(255, 255, 255, 0.082),
                status_active: rgba(129, 201, 149, 1.0),
                status_eco: rgba(253, 214, 99, 1.0),
                status_paused: rgba(138, 180, 248, 1.0),
                status_hibernated: rgba(197, 138, 249, 1.0),
                danger: rgba(242, 139, 130, 1.0),
            }
        } else {
            let tint = |w: f32, k: f32, a: f32| D2D1_COLOR_F {
                r: (w * (1.0 - k) + sr * k).clamp(0.0, 1.0),
                g: (w * (1.0 - k) + sg * k).clamp(0.0, 1.0),
                b: (w * (1.0 - k) + sb * k).clamp(0.0, 1.0),
                a,
            };
            Self {
                dark: false,
                ambient_waves: false,
                bg_wash_top: rgba(0, 0, 0, 0.0),
                bg_wash_mid: rgba(0, 0, 0, 0.0),
                header_bg: tint(0.95, 0.14, 0.42),
                layer_bg: tint(0.975, 0.10, 0.74),
                layer_border: rgba(15, 23, 42, 0.068),
                status_bg: tint(0.95, 0.14, 0.86),
                card_bg: tint(1.0, 0.045, 0.93),
                card_hover: tint(0.96, 0.09, 0.98),
                card_border: rgba(15, 23, 42, 0.082),
                glass_rim: rgba(255, 255, 255, 0.96),
                nav_hover: D2D1_COLOR_F { a: 0.075, ..accent },
                nav_pressed: D2D1_COLOR_F { a: 0.045, ..accent },
                text_primary: rgba(31, 35, 41, 0.96),
                text_secondary: rgba(95, 99, 104, 0.92),
                text_tertiary: rgba(128, 134, 139, 0.84),
                accent,
                accent_start: accent,
                accent_mid: accent,
                accent_end: accent,
                accent_hover_start: hover,
                accent_hover_mid: hover,
                accent_hover_end: hover,
                accent_text: on_accent,
                mint_start: accent,
                mint_mid: accent,
                mint_end: accent,
                mint_soft: soft,
                mint_border: border,
                mint_text: text_accent,
                mint_on_fill: on_accent,
                control_bg: tint(1.0, 0.04, 0.90),
                control_hover: tint(0.955, 0.09, 0.95),
                control_pressed: tint(0.92, 0.12, 0.90),
                control_border: rgba(15, 23, 42, 0.10),
                control_border_top: rgba(15, 23, 42, 0.07),
                control_border_bottom: rgba(15, 23, 42, 0.16),
                control_strong_border: rgba(95, 99, 104, 0.52),
                seg_track_bg: rgba(15, 23, 42, 0.052),
                seg_pill_bg: tint(1.0, 0.02, 0.98),
                seg_pill_border_top: rgba(15, 23, 42, 0.048),
                seg_pill_border_bottom: rgba(15, 23, 42, 0.14),
                divider: rgba(15, 23, 42, 0.070),
                status_active: rgba(24, 128, 56, 1.0),
                status_eco: rgba(176, 96, 0, 1.0),
                status_paused: rgba(25, 103, 210, 1.0),
                status_hibernated: rgba(132, 48, 206, 1.0),
                danger: rgba(217, 48, 37, 1.0),
            }
        }
    }

    /// Antigravity Dark palette over Win11 Fluent 2 Mica (Obsidian Graphite + Periwinkle Cobalt Blue).
    pub fn win11_dark_palette() -> Self {
        Self::win11_palette_with_accent(true, rgba(138, 180, 248, 1.0), rgba(174, 203, 250, 1.0))
    }

    /// Antigravity Light palette over Win11 Fluent 2 Mica (Cool Alabaster Porcelain + Google Cobalt Blue).
    pub fn win11_light_palette() -> Self {
        Self::win11_palette_with_accent(false, rgba(25, 103, 210, 1.0), rgba(23, 78, 166, 1.0))
    }

    fn win11_palette_with_accent(
        dark: bool,
        accent: D2D1_COLOR_F,
        text_accent: D2D1_COLOR_F,
    ) -> Self {
        let hover = if dark {
            D2D1_COLOR_F {
                r: (accent.r * 0.90 + 0.10).min(1.0),
                g: (accent.g * 0.90 + 0.10).min(1.0),
                b: (accent.b * 0.90 + 0.10).min(1.0),
                a: 1.0,
            }
        } else {
            D2D1_COLOR_F {
                r: (accent.r * 0.88).clamp(0.0, 1.0),
                g: (accent.g * 0.88).clamp(0.0, 1.0),
                b: (accent.b * 0.88).clamp(0.0, 1.0),
                a: 1.0,
            }
        };
        let on_accent = best_contrast_text(accent);
        let soft = D2D1_COLOR_F {
            a: if dark { 0.15 } else { 0.10 },
            ..accent
        };
        let border = D2D1_COLOR_F {
            a: if dark { 0.58 } else { 0.48 },
            ..accent
        };

        if dark {
            Self {
                dark: true,
                ambient_waves: false,
                bg_wash_top: rgba(0, 0, 0, 0.0),
                bg_wash_mid: rgba(0, 0, 0, 0.0),
                header_bg: rgba(18, 19, 23, 0.32),
                layer_bg: rgba(27, 29, 34, 0.62),
                layer_border: rgba(255, 255, 255, 0.068),
                status_bg: rgba(19, 21, 26, 0.70),
                card_bg: rgba(36, 39, 46, 0.68),
                card_hover: rgba(46, 50, 60, 0.82),
                card_border: rgba(255, 255, 255, 0.08),
                glass_rim: rgba(255, 255, 255, 0.055),
                nav_hover: rgba(138, 180, 248, 0.09),
                nav_pressed: rgba(138, 180, 248, 0.055),
                text_primary: rgba(241, 243, 246, 0.98),
                text_secondary: rgba(166, 174, 188, 0.86),
                text_tertiary: rgba(128, 136, 150, 0.66),
                accent,
                accent_start: accent,
                accent_mid: accent,
                accent_end: accent,
                accent_hover_start: hover,
                accent_hover_mid: hover,
                accent_hover_end: hover,
                accent_text: on_accent,
                mint_start: accent,
                mint_mid: accent,
                mint_end: accent,
                mint_soft: soft,
                mint_border: border,
                mint_text: text_accent,
                mint_on_fill: on_accent,
                control_bg: rgba(46, 50, 58, 0.70),
                control_hover: rgba(58, 63, 74, 0.84),
                control_pressed: rgba(32, 35, 42, 0.76),
                control_border: rgba(255, 255, 255, 0.095),
                control_border_top: rgba(255, 255, 255, 0.125),
                control_border_bottom: rgba(0, 0, 0, 0.28),
                control_strong_border: rgba(166, 174, 188, 0.56),
                seg_track_bg: rgba(16, 18, 22, 0.58),
                seg_pill_bg: rgba(52, 56, 66, 0.90),
                seg_pill_border_top: rgba(255, 255, 255, 0.125),
                seg_pill_border_bottom: rgba(0, 0, 0, 0.30),
                divider: rgba(255, 255, 255, 0.08),
                status_active: rgba(129, 201, 149, 1.0),
                status_eco: rgba(253, 214, 99, 1.0),
                status_paused: rgba(138, 180, 248, 1.0),
                status_hibernated: rgba(197, 138, 249, 1.0),
                danger: rgba(242, 139, 130, 1.0),
            }
        } else {
            Self {
                dark: false,
                ambient_waves: false,
                bg_wash_top: rgba(0, 0, 0, 0.0),
                bg_wash_mid: rgba(0, 0, 0, 0.0),
                header_bg: rgba(241, 243, 248, 0.38),
                layer_bg: rgba(248, 249, 252, 0.72),
                layer_border: rgba(15, 23, 42, 0.065),
                status_bg: rgba(241, 243, 248, 0.84),
                card_bg: rgba(255, 255, 255, 0.92),
                card_hover: rgba(241, 245, 252, 0.98),
                card_border: rgba(15, 23, 42, 0.08),
                glass_rim: rgba(255, 255, 255, 0.96),
                nav_hover: rgba(25, 103, 210, 0.07),
                nav_pressed: rgba(25, 103, 210, 0.042),
                text_primary: rgba(31, 35, 41, 0.96),
                text_secondary: rgba(95, 99, 104, 0.92),
                text_tertiary: rgba(128, 134, 139, 0.84),
                accent,
                accent_start: accent,
                accent_mid: accent,
                accent_end: accent,
                accent_hover_start: hover,
                accent_hover_mid: hover,
                accent_hover_end: hover,
                accent_text: on_accent,
                mint_start: accent,
                mint_mid: accent,
                mint_end: accent,
                mint_soft: soft,
                mint_border: border,
                mint_text: text_accent,
                mint_on_fill: on_accent,
                control_bg: rgba(255, 255, 255, 0.90),
                control_hover: rgba(241, 245, 252, 0.94),
                control_pressed: rgba(232, 238, 248, 0.90),
                control_border: rgba(15, 23, 42, 0.10),
                control_border_top: rgba(15, 23, 42, 0.07),
                control_border_bottom: rgba(15, 23, 42, 0.16),
                control_strong_border: rgba(95, 99, 104, 0.52),
                seg_track_bg: rgba(15, 23, 42, 0.050),
                seg_pill_bg: rgba(255, 255, 255, 0.98),
                seg_pill_border_top: rgba(15, 23, 42, 0.045),
                seg_pill_border_bottom: rgba(15, 23, 42, 0.14),
                divider: rgba(15, 23, 42, 0.068),
                status_active: rgba(24, 128, 56, 1.0),
                status_eco: rgba(176, 96, 0, 1.0),
                status_paused: rgba(25, 103, 210, 1.0),
                status_hibernated: rgba(132, 48, 206, 1.0),
                danger: rgba(217, 48, 37, 1.0),
            }
        }
    }

    /// Gemini-inspired warm sunset prism over warm obsidian velvet Mica (Dark Mode).
    /// Primary 3-stop silk gradient: Coral-Rose (#F4729A) -> Sunset Peach (#FB9252) -> Honey Gold (#FCD34D).
    /// Secondary 3-stop prism: Orchid Lavender (#C084FC) -> Warm Rose (#F472B6) -> Apricot (#FBA15B).
    pub fn warm_dark_palette() -> Self {
        Self {
            dark: true,
            ambient_waves: true,
            bg_wash_top: rgba(232, 82, 138, 0.13),
            bg_wash_mid: rgba(251, 146, 60, 0.055),
            header_bg: rgba(30, 19, 28, 0.48),
            layer_bg: rgba(26, 17, 25, 0.18),
            layer_border: rgba(255, 214, 194, 0.08),
            status_bg: rgba(24, 16, 24, 0.56),
            card_bg: rgba(36, 25, 34, 0.58),
            card_hover: rgba(52, 36, 48, 0.74),
            card_border: rgba(255, 198, 168, 0.16),
            glass_rim: rgba(255, 224, 196, 0.19),
            nav_hover: rgba(251, 168, 134, 0.10),
            nav_pressed: rgba(251, 168, 134, 0.06),
            text_primary: rgba(254, 248, 243, 0.97),
            text_secondary: rgba(220, 194, 184, 0.84),
            text_tertiary: rgba(210, 178, 168, 0.62),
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
            control_hover: rgba(255, 204, 178, 0.135),
            control_pressed: rgba(255, 204, 178, 0.050),
            control_border: rgba(255, 196, 166, 0.20),
            control_border_top: rgba(255, 222, 198, 0.24),
            control_border_bottom: rgba(255, 196, 166, 0.14),
            control_strong_border: rgba(255, 210, 186, 0.56),
            seg_track_bg: rgba(255, 204, 178, 0.075),
            seg_pill_bg: rgba(255, 212, 188, 0.18),
            seg_pill_border_top: rgba(255, 228, 208, 0.26),
            seg_pill_border_bottom: rgba(0, 0, 0, 0.24),
            divider: rgba(255, 198, 170, 0.12),
            status_active: rgba(251, 191, 36, 1.0),
            status_eco: rgba(251, 146, 60, 1.0),
            status_paused: rgba(244, 114, 182, 1.0),
            status_hibernated: rgba(192, 132, 252, 1.0),
            danger: rgba(251, 113, 133, 1.0),
        }
    }

    /// Gemini-inspired warm porcelain silk over Light Mica (Light Mode).
    /// Primary 3-stop jewel gradient: Berry Rose (#B62866) -> Sunset Coral (#C6442A) -> Burnished Amber (#B05A0A).
    /// Secondary 3-stop prism: Gemini Orchid (#7A38E0) -> Berry Rose (#B62A6A) -> Warm Terracotta (#C04826).
    pub fn warm_light_palette() -> Self {
        Self {
            dark: false,
            ambient_waves: true,
            bg_wash_top: rgba(236, 72, 153, 0.085),
            bg_wash_mid: rgba(249, 115, 22, 0.055),
            header_bg: rgba(255, 249, 245, 0.76),
            layer_bg: rgba(255, 252, 249, 0.36),
            layer_border: rgba(190, 92, 74, 0.10),
            status_bg: rgba(255, 246, 240, 0.82),
            card_bg: rgba(255, 253, 250, 0.84),
            card_hover: rgba(255, 245, 238, 0.96),
            card_border: rgba(190, 92, 74, 0.16),
            glass_rim: rgba(255, 255, 255, 0.94),
            nav_hover: rgba(214, 88, 68, 0.08),
            nav_pressed: rgba(214, 88, 68, 0.048),
            text_primary: rgba(42, 20, 24, 0.96),
            text_secondary: rgba(116, 80, 74, 0.86),
            text_tertiary: rgba(138, 100, 94, 0.68),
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
            control_hover: rgba(186, 76, 58, 0.11),
            control_pressed: rgba(186, 76, 58, 0.04),
            control_border: rgba(186, 84, 66, 0.20),
            control_border_top: rgba(186, 84, 66, 0.12),
            control_border_bottom: rgba(186, 84, 66, 0.26),
            control_strong_border: rgba(148, 72, 62, 0.48),
            seg_track_bg: rgba(186, 76, 58, 0.055),
            seg_pill_bg: rgba(255, 255, 255, 0.94),
            seg_pill_border_top: rgba(186, 84, 66, 0.08),
            seg_pill_border_bottom: rgba(186, 84, 66, 0.18),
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
            ambient_waves: true,
            bg_wash_top: rgba(12, 126, 218, 0.11),
            bg_wash_mid: rgba(32, 212, 184, 0.035),
            header_bg: rgba(8, 22, 38, 0.44),
            layer_bg: rgba(10, 24, 40, 0.18),
            layer_border: rgba(125, 211, 252, 0.08),
            status_bg: rgba(7, 18, 32, 0.52),
            card_bg: rgba(14, 28, 46, 0.56),
            card_hover: rgba(22, 43, 68, 0.72),
            card_border: rgba(125, 211, 252, 0.15),
            glass_rim: rgba(186, 240, 255, 0.16),
            nav_hover: rgba(125, 211, 252, 0.09),
            nav_pressed: rgba(125, 211, 252, 0.055),
            text_primary: rgba(240, 248, 254, 0.97),
            text_secondary: rgba(162, 194, 222, 0.82),
            text_tertiary: rgba(138, 174, 206, 0.60),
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
            control_hover: rgba(148, 214, 255, 0.13),
            control_pressed: rgba(148, 214, 255, 0.045),
            control_border: rgba(125, 211, 252, 0.19),
            control_border_top: rgba(186, 238, 255, 0.22),
            control_border_bottom: rgba(125, 211, 252, 0.12),
            control_strong_border: rgba(162, 214, 248, 0.54),
            seg_track_bg: rgba(148, 214, 255, 0.07),
            seg_pill_bg: rgba(148, 214, 255, 0.17),
            seg_pill_border_top: rgba(186, 238, 255, 0.24),
            seg_pill_border_bottom: rgba(0, 0, 0, 0.24),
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
            ambient_waves: true,
            bg_wash_top: rgba(14, 165, 233, 0.09),
            bg_wash_mid: rgba(32, 212, 184, 0.04),
            header_bg: rgba(244, 251, 255, 0.72),
            layer_bg: rgba(255, 255, 255, 0.36),
            layer_border: rgba(12, 116, 182, 0.09),
            status_bg: rgba(240, 249, 255, 0.78),
            card_bg: rgba(255, 255, 255, 0.80),
            card_hover: rgba(240, 250, 255, 0.95),
            card_border: rgba(12, 116, 182, 0.14),
            glass_rim: rgba(255, 255, 255, 0.92),
            nav_hover: rgba(14, 132, 206, 0.075),
            nav_pressed: rgba(14, 132, 206, 0.045),
            text_primary: rgba(11, 29, 48, 0.96),
            text_secondary: rgba(62, 92, 120, 0.86),
            text_tertiary: rgba(84, 116, 146, 0.68),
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
            control_hover: rgba(10, 114, 194, 0.10),
            control_pressed: rgba(10, 114, 194, 0.035),
            control_border: rgba(12, 116, 182, 0.19),
            control_border_top: rgba(12, 116, 182, 0.11),
            control_border_bottom: rgba(12, 116, 182, 0.25),
            control_strong_border: rgba(24, 96, 148, 0.48),
            seg_track_bg: rgba(10, 114, 194, 0.05),
            seg_pill_bg: rgba(255, 255, 255, 0.94),
            seg_pill_border_top: rgba(12, 116, 182, 0.08),
            seg_pill_border_bottom: rgba(12, 116, 182, 0.18),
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

pub fn rgb_u32(rgb: u32, a: f32) -> D2D1_COLOR_F {
    rgba(
        ((rgb >> 16) & 0xFF) as u8,
        ((rgb >> 8) & 0xFF) as u8,
        (rgb & 0xFF) as u8,
        a,
    )
}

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

fn best_contrast_text(bg: D2D1_COLOR_F) -> D2D1_COLOR_F {
    let l_bg = rel_luminance(bg);
    let c_white = (1.0 + 0.05) / (l_bg + 0.05);
    let c_black = (l_bg + 0.05) / 0.05;
    if c_black >= c_white {
        let soft_dark = rgba(12, 14, 18, 1.0);
        let c_soft_dark = (l_bg + 0.05) / (rel_luminance(soft_dark) + 0.05);
        if c_soft_dark >= 4.5 {
            soft_dark
        } else {
            rgba(0, 0, 0, 1.0)
        }
    } else {
        rgba(255, 255, 255, 1.0)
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
pub fn parse_accent_palette_bytes(bytes: &[u8], dark: bool) -> Option<(D2D1_COLOR_F, D2D1_COLOR_F)> {
    if bytes.len() < 24 {
        return None;
    }
    let entry = |idx: usize| -> Option<D2D1_COLOR_F> {
        let off = idx * 4;
        let r = *bytes.get(off)?;
        let g = *bytes.get(off + 1)?;
        let b = *bytes.get(off + 2)?;
        if r == 0 && g == 0 && b == 0 {
            return None;
        }
        Some(rgba(r, g, b, 1.0))
    };
    if dark {
        let fill = entry(1)?; // Light2
        let text_acc = entry(0).unwrap_or(fill); // Light3
        Some((fill, text_acc))
    } else {
        let fill = entry(4)?; // Dark1
        let text_acc = entry(5).unwrap_or(fill); // Dark2
        Some((fill, text_acc))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            ("win11_dark", ThemePalette::win11_dark_palette()),
            ("win11_light", ThemePalette::win11_light_palette()),
        ];
        for (name, p) in cases {
            for (stop_lbl, col) in [
                ("accent", p.accent),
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

    #[test]
    fn all_theme_palettes_meet_wcag_aa_contrast_for_solid_accent() {
        let cases = [
            ("warm_dark", ThemePalette::warm_dark_palette()),
            ("warm_light", ThemePalette::warm_light_palette()),
            ("ocean_dark", ThemePalette::ocean_dark_palette()),
            ("ocean_light", ThemePalette::ocean_light_palette()),
            ("win11_dark", ThemePalette::win11_dark_palette()),
            ("win11_light", ThemePalette::win11_light_palette()),
        ];
        for (name, p) in cases {
            let c = contrast_ratio(p.accent_text, p.accent);
            assert!(
                c >= 4.5,
                "{name} solid accent contrast too low: {c:.2}"
            );
        }
    }

    #[test]
    fn parses_windows_accent_palette_8_ramp_for_dark_and_light() {
        let mut bytes = [0u8; 32];
        // Light3 (idx 0)
        bytes[0..4].copy_from_slice(&[153, 235, 255, 255]);
        // Light2 (idx 1)
        bytes[4..8].copy_from_slice(&[96, 205, 255, 255]);
        // Light1 (idx 2)
        bytes[8..12].copy_from_slice(&[56, 178, 240, 255]);
        // Base (idx 3)
        bytes[12..16].copy_from_slice(&[0, 120, 212, 255]);
        // Dark1 (idx 4)
        bytes[16..20].copy_from_slice(&[0, 95, 184, 255]);
        // Dark2 (idx 5)
        bytes[20..24].copy_from_slice(&[0, 62, 146, 255]);

        let (d_fill, d_txt) = parse_accent_palette_bytes(&bytes, true).unwrap();
        assert!((d_fill.r - 96.0 / 255.0).abs() < 0.001);
        assert!((d_fill.b - 1.0).abs() < 0.001);
        assert!((d_txt.r - 153.0 / 255.0).abs() < 0.001);

        let (l_fill, l_txt) = parse_accent_palette_bytes(&bytes, false).unwrap();
        assert!((l_fill.g - 95.0 / 255.0).abs() < 0.001);
        assert!((l_fill.b - 184.0 / 255.0).abs() < 0.001);
        assert!((l_txt.b - 146.0 / 255.0).abs() < 0.001);

        assert!(parse_accent_palette_bytes(&[0u8; 16], true).is_none());
        assert!(parse_accent_palette_bytes(&[0u8; 32], true).is_none());
    }

    #[test]
    fn default_win11_palette_matches_antigravity_signature_accents() {
        let dark = ThemePalette::win11_dark_palette();
        assert!((dark.accent.r - 138.0 / 255.0).abs() < 0.002);
        assert!((dark.accent.g - 180.0 / 255.0).abs() < 0.002);
        assert!((dark.accent.b - 248.0 / 255.0).abs() < 0.002);

        let light = ThemePalette::win11_light_palette();
        assert!((light.accent.r - 25.0 / 255.0).abs() < 0.002);
        assert!((light.accent.g - 103.0 / 255.0).abs() < 0.002);
        assert!((light.accent.b - 210.0 / 255.0).abs() < 0.002);
    }

    #[test]
    fn custom_palette_meets_wcag_aa_across_extreme_colors() {
        let samples = [
            (0x000000, 0x000000),
            (0xFFFFFF, 0xFFFFFF),
            (0x777777, 0x777777),
            (0xFF0000, 0x1A0B0E),
            (0x00FF00, 0x0B1A12),
            (0x0000FF, 0x0D1324),
            (0xFFFF00, 0x201E12),
            (0x8AB4F8, 0x1B1D22),
            (0x34D399, 0x101F1C),
            (0xA78BFA, 0x1B1829),
            (0xFB7185, 0x24161D),
            (0xF59E0B, 0x221B12),
            (0x22D3EE, 0x0F1E24),
            (0x1967D2, 0xF4F7FC),
        ];
        for dark in [true, false] {
            for (acc, surf) in samples {
                let p = ThemePalette::custom_palette(dark, acc, surf);
                let c = contrast_ratio(p.accent_text, p.accent);
                assert!(
                    c >= 4.5,
                    "custom contrast too low for dark={dark} #{acc:06X}: {c:.2}"
                );
            }
        }
    }
}
