mod en;
mod es;
mod fr;
mod ja;
mod zh;

use windows::Win32::Globalization::GetUserDefaultUILanguage;

/// User-selected language setting (`Auto` detects the Windows UI language on startup).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LanguageSetting {
    Auto,
    Zh,
    Ja,
    En,
    Es,
    Fr,
}

impl LanguageSetting {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Zh => "zh",
            Self::Ja => "ja",
            Self::En => "en",
            Self::Es => "es",
            Self::Fr => "fr",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "zh" | "zh-cn" | "zh-hans" | "zh-tw" => Self::Zh,
            "ja" | "jp" | "ja-jp" => Self::Ja,
            "en" | "en-us" | "en-gb" => Self::En,
            "es" | "es-es" | "es-419" => Self::Es,
            "fr" | "fr-fr" => Self::Fr,
            _ => Self::Auto,
        }
    }

    pub fn resolve(self) -> Lang {
        match self {
            Self::Auto => detect_system_language(),
            Self::Zh => Lang::Zh,
            Self::Ja => Lang::Ja,
            Self::En => Lang::En,
            Self::Es => Lang::Es,
            Self::Fr => Lang::Fr,
        }
    }
}

/// Resolved active display language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Zh,
    Ja,
    En,
    Es,
    Fr,
}

impl Lang {
    pub fn font_family(self) -> &'static str {
        match self {
            Self::Zh => "Microsoft YaHei UI",
            Self::Ja => "Yu Gothic UI",
            Self::En | Self::Es | Self::Fr => "Segoe UI",
        }
    }

    pub fn locale_tag(self) -> &'static str {
        match self {
            Self::Zh => "zh-CN",
            Self::Ja => "ja-JP",
            Self::En => "en-US",
            Self::Es => "es-ES",
            Self::Fr => "fr-FR",
        }
    }
}

/// Maps Windows `GetUserDefaultUILanguage()` primary LANGID to one of the 5 supported languages.
pub fn detect_system_language() -> Lang {
    let lang_id = unsafe { GetUserDefaultUILanguage() };
    lang_from_win32_langid(lang_id)
}

pub fn lang_from_win32_langid(lang_id: u16) -> Lang {
    let primary = lang_id & 0x03FF;
    match primary {
        0x04 => Lang::Zh, // LANG_CHINESE
        0x11 => Lang::Ja, // LANG_JAPANESE
        0x0A => Lang::Es, // LANG_SPANISH
        0x0C => Lang::Fr, // LANG_FRENCH
        _ => Lang::En,    // Default to English
    }
}

/// Complete localized string table for TinyFlow (5 languages, zero heap allocation).
pub struct Strings {
    // Tabs & Nav Rail
    pub tab_wallpapers: &'static str,
    pub tab_playback: &'static str,
    pub tab_power: &'static str,
    pub tab_system: &'static str,
    pub lbl_nav_engine: &'static str,
    pub btn_pause: &'static str,
    pub btn_resume: &'static str,
    pub btn_start_engine: &'static str,

    // Install banners & onboarding
    pub banner_downloads: &'static str,
    pub banner_portable: &'static str,
    pub btn_quick_install: &'static str,
    pub onboard_title: &'static str,
    pub onboard_subtitle: &'static str,
    pub onboard_step1_t: &'static str,
    pub onboard_step1_d: &'static str,
    pub onboard_step2_t: &'static str,
    pub onboard_step2_d: &'static str,
    pub onboard_step3_t: &'static str,
    pub onboard_step3_d: &'static str,
    pub btn_pick_first: &'static str,

    // Wallpapers tab
    pub daemon_offline_short: &'static str,
    pub btn_import: &'static str,
    pub badge_active: &'static str,
    pub badge_copy: &'static str,
    pub badge_missing: &'static str,
    pub btn_clean_missing: &'static str,
    pub loading_thumb: &'static str,
    pub loading_file_info: &'static str,
    pub no_video_dimensions: &'static str,
    pub lbl_library_count: &'static str,

    // Playback & Power tabs
    pub sec_display: &'static str,
    pub sec_pacing: &'static str,
    pub lbl_scale: &'static str,
    pub sub_scale: &'static str,
    pub opt_cover: &'static str,
    pub opt_contain: &'static str,
    pub opt_stretch: &'static str,
    pub lbl_cover_pos: &'static str,
    pub sub_cover_pos: &'static str,
    pub cover_pos_no_crop_hint: &'static str,
    pub lbl_playback_mode: &'static str,
    pub opt_mode_low: &'static str,
    pub opt_mode_balanced: &'static str,
    pub opt_mode_fidelity: &'static str,
    pub mode_low_summary: &'static str,
    pub mode_balanced_summary: &'static str,
    pub mode_fidelity_summary: &'static str,
    pub sub_playback_mode: &'static str,
    pub lbl_fps: &'static str,
    pub sub_fps: &'static str,
    pub opt_fps_rec: &'static str,
    pub opt_fps_native: &'static str,
    pub lbl_speed: &'static str,
    pub sub_speed: &'static str,
    pub lbl_dim: &'static str,
    pub sub_dim: &'static str,
    pub sec_screensaver: &'static str,
    pub lbl_screensaver_idle: &'static str,
    pub sub_screensaver_idle: &'static str,
    pub tog_screensaver_clock: &'static str,
    pub sub_screensaver_clock: &'static str,
    pub lbl_screensaver_preview: &'static str,
    pub btn_screensaver_preview: &'static str,
    pub sec_transcode: &'static str,
    pub lbl_transcode_bitrate: &'static str,
    pub sub_transcode_bitrate: &'static str,
    pub opt_bitrate_auto: &'static str,
    pub tog_transcode_crop: &'static str,
    pub sub_transcode_crop: &'static str,
    pub banner_oversize_prefix: &'static str,
    pub banner_oversize_suffix: &'static str,
    pub btn_make_compressed: &'static str,
    pub ctx_adaptive: &'static str,
    pub ctx_remaster_orig: &'static str,
    pub ctx_compress_2k: &'static str,
    pub ctx_compress_1080: &'static str,
    pub ctx_compress_720: &'static str,
    pub ctx_apply_wall: &'static str,
    pub ctx_reveal_file: &'static str,
    pub ctx_remove_wall: &'static str,
    pub ctx_delete_file: &'static str,
    pub ctx_confirm_delete_file: &'static str,
    pub ctx_variant_source: &'static str,
    pub ctx_variant_orig: &'static str,
    pub ctx_switch_prefix: &'static str,
    pub ctx_clean_derived: &'static str,
    pub ctx_confirm_clean_derived: &'static str,
    pub toast_cleaned_derived: &'static str,

    pub sec_sleep: &'static str,
    pub lbl_occ: &'static str,
    pub sub_occ: &'static str,
    pub opt_occ_smart: &'static str,
    pub opt_occ_max: &'static str,
    pub opt_off: &'static str,
    pub lbl_hib_delay: &'static str,
    pub sub_hib_delay: &'static str,
    pub tog_fs_hibernate: &'static str,
    pub tog_battery_saver: &'static str,
    pub tog_static_sync: &'static str,
    pub tog_hotkeys: &'static str,
    pub sub_hotkeys: &'static str,

    pub sec_power: &'static str,
    pub lbl_battery: &'static str,
    pub sub_battery: &'static str,
    pub opt_bat_pause: &'static str,
    pub lbl_playlist_order: &'static str,
    pub opt_order_seq: &'static str,
    pub opt_order_rand: &'static str,
    pub opt_on_video_end: &'static str,
    pub opt_on_boot: &'static str,
    pub lbl_group_bar: &'static str,
    pub lbl_group_single: &'static str,
    pub lbl_group_prefix: &'static str,
    pub lbl_group_trigger: &'static str,
    pub lbl_group_seq_prefix: &'static str,
    pub btn_group_new: &'static str,
    pub btn_group_edit: &'static str,
    pub btn_group_done: &'static str,
    pub btn_group_play: &'static str,
    pub btn_group_pick: &'static str,
    pub btn_next_now: &'static str,
    pub menu_clear_group: &'static str,
    pub menu_delete_group: &'static str,
    pub ctx_confirm_delete_group: &'static str,
    pub tip_group_pick_order: &'static str,
    pub tog_prefer_igpu: &'static str,
    pub tog_eco_qos: &'static str,
    pub sec_app_rules: &'static str,
    pub lbl_blacklist: &'static str,
    pub sub_blacklist: &'static str,
    pub lbl_whitelist: &'static str,
    pub sub_whitelist: &'static str,
    pub btn_pick_exe: &'static str,
    pub lbl_running_apps: &'static str,

    // System & Diagnostics tab
    pub sec_telemetry: &'static str,
    pub kpi_mem: &'static str,
    pub kpi_gpu: &'static str,
    pub kpi_topo: &'static str,
    pub kpi_power: &'static str,
    pub pwr_ac: &'static str,
    pub pwr_bat: &'static str,
    pub pwr_bat_saver: &'static str,
    pub hw_decode_ok: &'static str,
    pub sw_decode_warn: &'static str,
    pub state_sleeping: &'static str,
    pub no_video_selected: &'static str,
    pub daemon_offline_diag: &'static str,

    pub sec_general: &'static str,
    pub sec_install: &'static str,
    pub lbl_language: &'static str,
    pub opt_lang_auto: &'static str,
    pub lbl_ui_theme: &'static str,
    pub opt_theme_warm: &'static str,
    pub opt_theme_ocean: &'static str,
    pub opt_theme_win11: &'static str,
    pub opt_theme_custom: &'static str,
    pub lbl_custom_theme: &'static str,
    pub sub_custom_theme: &'static str,
    pub lbl_custom_accent: &'static str,
    pub lbl_custom_surface: &'static str,
    pub opt_mode_auto: &'static str,
    pub opt_mode_dark: &'static str,
    pub opt_mode_light: &'static str,
    pub lbl_ui_layout: &'static str,
    pub opt_layout_grid: &'static str,
    pub opt_layout_list: &'static str,
    pub tog_autostart: &'static str,
    pub btn_open_folder: &'static str,
    pub btn_check_update: &'static str,
    pub btn_install_now: &'static str,
    pub btn_repair_shortcuts: &'static str,
    pub btn_reattach: &'static str,
    pub btn_trim: &'static str,
    pub st_installed: &'static str,
    pub st_installed_elsewhere: &'static str,
    pub st_portable_dl: &'static str,
    pub st_portable: &'static str,
    pub sec_credits: &'static str,
    pub btn_github_star: &'static str,
    pub btn_share_project: &'static str,
    pub toast_share_copied: &'static str,
    pub btn_copy_diag: &'static str,
    pub toast_diag_copied: &'static str,
    pub star_modal_badge: &'static str,
    pub star_modal_title: &'static str,
    pub star_modal_body: &'static str,
    pub star_btn_go: &'static str,
    pub star_btn_later: &'static str,
    pub star_btn_never: &'static str,
    pub toast_star_thanks: &'static str,
    pub state_on: &'static str,
    pub state_off: &'static str,
    pub st_engine_active: &'static str,
    pub st_engine_eco: &'static str,
    pub st_engine_paused: &'static str,
    pub st_engine_hibernated: &'static str,
    pub st_engine_idle: &'static str,

    // Tray & dialogs
    pub tray_tip_default: &'static str,
    pub tray_open_settings: &'static str,
    pub tray_pick_video: &'static str,
    pub tray_recent: &'static str,
    pub tray_next_wall: &'static str,
    pub tray_screensaver: &'static str,
    pub tray_pause: &'static str,
    pub tray_resume: &'static str,
    pub tray_reattach: &'static str,
    pub tray_trim: &'static str,
    pub tray_quit: &'static str,
    pub picker_title: &'static str,
    pub picker_videos: &'static str,
    pub picker_all: &'static str,
    pub picker_exe_title: &'static str,
    pub picker_exes: &'static str,

    // Toasts & messages
    pub toast_saved: &'static str,
    pub toast_save_failed: &'static str,
    pub toast_video_busy: &'static str,
    pub toast_import_partial: &'static str,
    pub toast_saved_offline: &'static str,
    pub toast_engine_started: &'static str,
    pub toast_group_added: &'static str,
    pub toast_group_removed: &'static str,
    pub toast_group_created: &'static str,
    pub toast_group_deleted: &'static str,
    pub toast_group_empty: &'static str,
    pub toast_switched_next: &'static str,
    pub toast_unsupported: &'static str,
    pub toast_missing_file: &'static str,
    pub toast_cleaned_missing: &'static str,
    pub toast_static_restored: &'static str,
    pub toast_installed: &'static str,
    pub toast_reattached: &'static str,
    pub toast_trimmed: &'static str,
    pub toast_optimizing: &'static str,
    pub toast_adaptive_source: &'static str,
    pub toast_adaptive_copy: &'static str,
    pub toast_optimized_ok: &'static str,
    pub toast_converting_mp4: &'static str,
    pub toast_converted_ok: &'static str,
    pub toast_copy_exists: &'static str,
    pub toast_file_deleted: &'static str,
    pub toast_file_delete_failed: &'static str,
    pub status_offline_bar: &'static str,
    pub uninstall_done_title: &'static str,
    pub uninstall_done_body: &'static str,
}

pub fn tr(lang: Lang) -> &'static Strings {
    match lang {
        Lang::Zh => &zh::STR_ZH,
        Lang::Ja => &ja::STR_JA,
        Lang::En => &en::STR_EN,
        Lang::Es => &es::STR_ES,
        Lang::Fr => &fr::STR_FR,
    }
}

pub fn localized_engine_state(lang: Lang, st: &str) -> &'static str {
    let s = tr(lang);
    match st {
        "Active" => s.st_engine_active,
        "EcoThrottled" => s.st_engine_eco,
        "Paused" => s.st_engine_paused,
        "Hibernated" => s.st_engine_hibernated,
        _ => s.st_engine_idle,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_win32_langids_correctly() {
        assert_eq!(lang_from_win32_langid(0x0804), Lang::Zh); // zh-CN
        assert_eq!(lang_from_win32_langid(0x0404), Lang::Zh); // zh-TW
        assert_eq!(lang_from_win32_langid(0x0411), Lang::Ja); // ja-JP
        assert_eq!(lang_from_win32_langid(0x0409), Lang::En); // en-US
        assert_eq!(lang_from_win32_langid(0x0C0A), Lang::Es); // es-ES
        assert_eq!(lang_from_win32_langid(0x040C), Lang::Fr); // fr-FR
        assert_eq!(lang_from_win32_langid(0x0407), Lang::En); // de-DE fallback -> En
    }

    #[test]
    fn localized_engine_state_covers_all_states_and_languages() {
        let langs = [Lang::Zh, Lang::Ja, Lang::En, Lang::Es, Lang::Fr];
        let states = ["Active", "EcoThrottled", "Paused", "Hibernated", "Idle"];
        for lang in langs {
            for st in states {
                let text = localized_engine_state(lang, st);
                assert!(!text.is_empty());
                assert_ne!(text, "EcoThrottled");
                assert_ne!(text, "Hibernated");
            }
        }
    }

    #[test]
    fn all_info_hints_are_normalized_across_languages() {
        let langs = [Lang::Zh, Lang::Ja, Lang::En, Lang::Es, Lang::Fr];
        for lang in langs {
            let s = tr(lang);
            let expected_end = match lang {
                Lang::Zh | Lang::Ja => '。',
                Lang::En | Lang::Es | Lang::Fr => '.',
            };
            let hints = [
                ("sub_scale", s.sub_scale),
                ("sub_cover_pos", s.sub_cover_pos),
                ("sub_playback_mode", s.sub_playback_mode),
                ("sub_fps", s.sub_fps),
                ("sub_speed", s.sub_speed),
                ("sub_dim", s.sub_dim),
                ("sub_screensaver_idle", s.sub_screensaver_idle),
                ("sub_screensaver_clock", s.sub_screensaver_clock),
                ("sub_transcode_bitrate", s.sub_transcode_bitrate),
                ("sub_transcode_crop", s.sub_transcode_crop),
                ("sub_occ", s.sub_occ),
                ("sub_hib_delay", s.sub_hib_delay),
                ("sub_hotkeys", s.sub_hotkeys),
                ("sub_battery", s.sub_battery),
                ("sub_blacklist", s.sub_blacklist),
                ("sub_whitelist", s.sub_whitelist),
                ("sub_custom_theme", s.sub_custom_theme),
            ];
            for (name, txt) in hints {
                assert!(!txt.is_empty(), "{lang:?} {name} must not be empty");
                assert_eq!(txt.trim(), txt, "{lang:?} {name} has stray whitespace");
                assert!(
                    txt.ends_with(expected_end),
                    "{lang:?} {name} should end with {expected_end:?}: {txt}"
                );
            }
            assert!(
                !s.tog_hotkeys.contains("Ctrl+"),
                "{lang:?} tog_hotkeys should keep shortcut details inside sub_hotkeys popover"
            );
        }
    }
}
