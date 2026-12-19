use std::fs;
use std::path::{Path, PathBuf};

use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

use crate::i18n::LanguageSetting;

use super::autostart::is_autostart_enabled;
use super::model::{
    format_hex_rgb, parse_hex_rgb, AppConfig, BatteryPolicy, CustomThemeMode, ImportResolution,
    OcclusionMode, PlaybackMode, PlaylistOrder, ScaleMode, UiLayout, UiThemeStyle, VideoGroup, PLAYLIST_ON_BOOT,
    PLAYLIST_ON_VIDEO_END, STAR_PROMPT_USAGE_THRESHOLD_SECS,
};

/// Cross-process RAII mutex serializing read-modify-write access to `config.ini` between the
/// background daemon and the short-lived `--settings` UI process.
struct ConfigFileLock {
    handle: Option<HANDLE>,
    locked: bool,
}

impl ConfigFileLock {
    fn acquire() -> Self {
        unsafe {
            let Ok(h) = CreateMutexW(None, false, w!("Local\\TinyFlow_Config_Lock_v1")) else {
                return Self {
                    handle: None,
                    locked: false,
                };
            };
            if h.0.is_null() {
                return Self {
                    handle: None,
                    locked: false,
                };
            }
            // WAIT_OBJECT_0 (0) or WAIT_ABANDONED (0x80) both grant ownership.
            let wait = WaitForSingleObject(h, 1500);
            let locked = wait.0 == 0 || wait.0 == 0x80;
            Self {
                handle: Some(h),
                locked,
            }
        }
    }
}

impl Drop for ConfigFileLock {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            unsafe {
                if self.locked {
                    let _ = ReleaseMutex(h);
                }
                let _ = CloseHandle(h);
            }
        }
    }
}


impl AppConfig {
    pub fn config_dir() -> PathBuf {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            PathBuf::from(local).join("TinyFlow")
        } else {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                .unwrap_or_else(|| PathBuf::from("."))
        }
    }

    pub fn config_path() -> PathBuf {
        Self::config_dir().join("config.ini")
    }

    pub fn load() -> Self {
        Self::load_from_path(&Self::config_path())
    }

    pub fn load_from_path(path: &Path) -> Self {
        let mut cfg = Self::default();
        let mut ignore_loaded = false;
        let mut legacy_cover_offset_x: Option<u8> = None;
        let mut screensaver_secs_loaded = false;
        let mut fps_cap = None;
        let mut battery_policy = None;
        if let Some(text) = read_config_text_with_recovery(path) {
            let clean = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
            for raw_line in clean.lines() {
                let line = raw_line.trim();
                if line.is_empty() || line.starts_with('#') || line.starts_with('[') {
                    continue;
                }
                let Some((k, v)) = line.split_once('=') else {
                    continue;
                };
                let key = k.trim();
                let val = v.trim();
                match key {
                    "language" => cfg.language = LanguageSetting::from_str(val),
                    "ui_theme" => cfg.ui_theme = UiThemeStyle::from_str(val),
                    "custom_theme_accent" => {
                        if let Some(rgb) = parse_hex_rgb(val) {
                            cfg.custom_theme.accent_rgb = rgb;
                        }
                    }
                    "custom_theme_surface" => {
                        if let Some(rgb) = parse_hex_rgb(val) {
                            cfg.custom_theme.surface_rgb = rgb;
                        }
                    }
                    "custom_theme_mode" => {
                        cfg.custom_theme.mode = CustomThemeMode::from_str(val);
                    }
                    "ui_layout" => cfg.ui_layout = UiLayout::from_str(val),
                    "video_path" => cfg.video_path = val.to_string(),
                    "scale_mode" => cfg.scale_mode = ScaleMode::from_str(val),
                    "cover_offset_x" => {
                        // Legacy beta.2 global offset: migrated onto `video_path` below if non-50.
                        if let Ok(v) = val.parse::<u8>() {
                            legacy_cover_offset_x = Some(v.min(100));
                        }
                    }
                    "cover_offset" => {
                        if let Some((vpath, off_s)) = val.rsplit_once('|') {
                            let vpath = vpath.trim();
                            if !vpath.is_empty() {
                                if let Ok(v) = off_s.trim().parse::<u8>() {
                                    cfg.set_cover_offset_for(vpath, v);
                                }
                            }
                        }
                    }
                    "cover_offset_y" => {
                        if let Some((vpath, off_s)) = val.rsplit_once('|') {
                            let vpath = vpath.trim();
                            if !vpath.is_empty() {
                                if let Ok(v) = off_s.trim().parse::<u8>() {
                                    cfg.set_cover_offset_y_for(vpath, v);
                                }
                            }
                        }
                    }
                    "playback_mode" => cfg.playback_mode = PlaybackMode::from_str(val),
                    "adaptive_choice" => {
                        if let Some((name, selected)) = val.split_once('|') {
                            let mode = PlaybackMode::from_str(name);
                            if name == mode.as_str() && !selected.is_empty() {
                                cfg.remember_adaptive_choice(mode, selected);
                            }
                        }
                    }
                    "fps_cap" => fps_cap = val.parse().ok(),
                    "speed_percent" => cfg.speed_percent = val.parse().unwrap_or(100).clamp(25, 200),
                    "dim_percent" => cfg.dim_percent = val.parse().unwrap_or(0).min(60),
                    "screensaver_idle_secs" => {
                        cfg.screensaver_idle_secs = val.parse().unwrap_or(0).min(7200);
                        screensaver_secs_loaded = true;
                    }
                    "screensaver_show_clock" => {
                        cfg.screensaver_show_clock = parse_bool(val, false);
                    }
                    "screensaver_idle_mins" => {
                        if !screensaver_secs_loaded {
                            cfg.screensaver_idle_secs =
                                val.parse::<u32>().unwrap_or(0).min(120) * 60;
                        }
                    }
                    "import_resolution" => cfg.import_resolution = ImportResolution::from_str(val),
                    "transcode_crop_to_cover" => {
                        cfg.transcode_crop_to_cover = parse_bool(val, false)
                    }
                    "transcode_bitrate_percent" => {
                        let v: u8 = val.parse().unwrap_or(0);
                        cfg.transcode_bitrate_percent = if v == 0 { 0 } else { v.clamp(10, 95) };
                    }
                    "battery_policy" => battery_policy = Some(BatteryPolicy::from_str(val)),
                    "occlusion_mode" => cfg.occlusion_mode = OcclusionMode::from_str(val),
                    "hibernate_delay_secs" => cfg.hibernate_delay_secs = val.parse().unwrap_or(15),
                    "hibernate_on_fullscreen" => {
                        cfg.hibernate_on_fullscreen = parse_bool(val, true)
                    }
                    "pause_on_battery_saver" => {
                        cfg.pause_on_battery_saver = parse_bool(val, true)
                    }
                    "sync_static_wallpaper" => cfg.sync_static_wallpaper = parse_bool(val, true),
                    "original_static_wallpaper" => cfg.original_static_wallpaper = val.to_string(),
                    "original_static_position" => {
                        cfg.original_static_position = val.parse().unwrap_or(-1)
                    }
                    "hotkeys_enabled" => cfg.hotkeys_enabled = parse_bool(val, true),
                    "playlist_interval_mins" => {
                        cfg.playlist_interval_mins = match val.to_ascii_lowercase().as_str() {
                            "eof" | "end" => PLAYLIST_ON_VIDEO_END,
                            "boot" => PLAYLIST_ON_BOOT,
                            _ => val.parse().unwrap_or(0),
                        };
                    }
                    "playlist_order" => {
                        cfg.playlist_order = PlaylistOrder::from_str(val);
                    }
                    "active_group" => {
                        cfg.active_group = val.to_string();
                    }
                    "group_def" => {
                        let name = val.trim();
                        if !name.is_empty() && !cfg.groups.iter().any(|g| g.name == name) {
                            cfg.groups.push(VideoGroup {
                                name: name.to_string(),
                                videos: Vec::new(),
                            });
                        }
                    }
                    "group_item" => {
                        if let Some((gname, vpath)) = val.split_once('|') {
                            let gname = gname.trim();
                            let vpath = vpath.trim();
                            if !gname.is_empty() && !vpath.is_empty() {
                                if let Some(g) = cfg.groups.iter_mut().find(|g| g.name == gname) {
                                    if !g.videos.iter().any(|x| x.eq_ignore_ascii_case(vpath)) {
                                        g.videos.push(vpath.to_string());
                                    }
                                } else {
                                    cfg.groups.push(VideoGroup {
                                        name: gname.to_string(),
                                        videos: vec![vpath.to_string()],
                                    });
                                }
                            }
                        }
                    }
                    "playlist_group" => {
                        // Backwards-compatible migration from v0.8.0 flat `playlist_group=` entries
                        if !val.is_empty() {
                            const LEGACY_NAME: &str = "Group 1";
                            if let Some(g) = cfg.groups.iter_mut().find(|g| g.name == LEGACY_NAME) {
                                if !g.videos.iter().any(|x| x.eq_ignore_ascii_case(val)) {
                                    g.videos.push(val.to_string());
                                }
                            } else {
                                cfg.groups.push(VideoGroup {
                                    name: LEGACY_NAME.to_string(),
                                    videos: vec![val.to_string()],
                                });
                            }
                            if cfg.active_group.is_empty() {
                                cfg.active_group = LEGACY_NAME.to_string();
                            }
                        }
                    }
                    "force_hibernate_apps" => {
                        cfg.force_hibernate_apps = parse_csv(val);
                    }
                    "ignore_occlusion_apps" => {
                        ignore_loaded = true;
                        cfg.ignore_occlusion_apps = parse_csv(val);
                    }
                    "prefer_igpu" => cfg.prefer_igpu = parse_bool(val, true),
                    "eco_qos" => cfg.eco_qos = parse_bool(val, true),
                    "autostart" => cfg.autostart = parse_bool(val, false),
                    "manual_paused" => cfg.manual_paused = parse_bool(val, false),
                    "dismiss_install_banner" => {
                        cfg.dismiss_install_banner = parse_bool(val, false)
                    }
                    "usage_seconds" => {
                        cfg.usage_seconds = val.parse::<u64>().unwrap_or(0);
                    }
                    "star_prompt_dismissed" => {
                        cfg.star_prompt_dismissed = parse_bool(val, false);
                    }
                    "star_prompt_next_secs" => {
                        cfg.star_prompt_next_secs = val
                            .parse::<u64>()
                            .unwrap_or(STAR_PROMPT_USAGE_THRESHOLD_SECS)
                            .max(STAR_PROMPT_USAGE_THRESHOLD_SECS);
                    }
                    "default_wallpaper_seeded" => {
                        cfg.default_wallpaper_seeded = parse_bool(val, false);
                    }
                    "config_rev" => {
                        cfg.config_rev = val.parse::<u64>().unwrap_or(0);
                    }
                    "library"
                        if !val.is_empty()
                            && !cfg.library.iter().any(|x| x.eq_ignore_ascii_case(val)) =>
                    {
                        cfg.library.push(val.to_string());
                    }
                    _ => {}
                }
            }
        }
        cfg.fps_cap = fps_cap.unwrap_or_else(|| cfg.playback_mode.fps_cap());
        cfg.battery_policy = battery_policy.unwrap_or_else(|| cfg.playback_mode.battery_policy());
        if !ignore_loaded && cfg.ignore_occlusion_apps.is_empty() {
            cfg.ignore_occlusion_apps = vec![
                "rainmeter.exe".to_string(),
                "translucenttb.exe".to_string(),
            ];
        }
        cfg.autostart = is_autostart_enabled();
        if !cfg.video_path.is_empty() {
            cfg.add_to_library(&cfg.video_path.clone());
            if let Some(leg) = legacy_cover_offset_x {
                if leg != 50 && cfg.video_cover_offsets.is_empty() {
                    let active = cfg.video_path.clone();
                    cfg.set_cover_offset_for(&active, leg);
                }
            }
        }
        cfg
    }

    #[allow(dead_code)]
    pub fn save(&self) -> std::io::Result<()> {
        let _lock = ConfigFileLock::acquire();
        self.save_to_path(&Self::config_path())
    }

    /// Applies an atomic read-modify-write patch directly against the latest on-disk `config.ini`
    /// under a cross-process mutex so background daemon writes (hotkeys, playlist rotation, usage
    /// time, static-wallpaper backup) NEVER clobber settings edited concurrently in `--settings`.
    pub fn update_on_disk<F: FnOnce(&mut AppConfig)>(patch: F) -> std::io::Result<AppConfig> {
        let _lock = ConfigFileLock::acquire();
        Self::update_on_disk_at(&Self::config_path(), patch)
    }

    pub fn update_on_disk_at<F: FnOnce(&mut AppConfig)>(
        path: &Path,
        patch: F,
    ) -> std::io::Result<AppConfig> {
        let mut disk = Self::load_from_path(path);
        patch(&mut disk);
        disk.config_rev = disk.config_rev.saturating_add(1);
        disk.save_to_path(path)?;
        Ok(disk)
    }

    /// Merges ONLY fields where `self` differs from `base` onto `target` (the latest on-disk
    /// config), preserving concurrent daemon runtime updates (`video_path`, `manual_paused`,
    /// `usage_seconds`, `original_static_*`) whenever the UI did not intentionally modify them.
    pub fn merge_diff_onto(&self, base: &AppConfig, target: &mut AppConfig) {
        if self.language != base.language {
            target.language = self.language;
        }
        if self.ui_theme != base.ui_theme {
            target.ui_theme = self.ui_theme;
        }
        if self.custom_theme != base.custom_theme {
            target.custom_theme = self.custom_theme;
        }
        if self.ui_layout != base.ui_layout {
            target.ui_layout = self.ui_layout;
        }
        if self.video_path != base.video_path {
            target.video_path = self.video_path.clone();
        }
        if self.library != base.library {
            target.library = self.library.clone();
        }
        for key in base.adaptive_choices.keys() {
            if !self.adaptive_choices.contains_key(key) {
                target.adaptive_choices.remove(key);
            }
        }
        for (key, choices) in &self.adaptive_choices {
            if base.adaptive_choices.get(key) != Some(choices) {
                target.adaptive_choices.insert(key.clone(), choices.clone());
            }
        }
        if self.scale_mode != base.scale_mode {
            target.scale_mode = self.scale_mode;
        }
        if self.video_cover_offsets != base.video_cover_offsets {
            target.video_cover_offsets = self.video_cover_offsets.clone();
        }
        if self.video_cover_offsets_y != base.video_cover_offsets_y {
            target.video_cover_offsets_y = self.video_cover_offsets_y.clone();
        }
        if self.playback_mode != base.playback_mode {
            target.playback_mode = self.playback_mode;
        }
        if self.fps_cap != base.fps_cap {
            target.fps_cap = self.fps_cap;
        }
        if self.speed_percent != base.speed_percent {
            target.speed_percent = self.speed_percent;
        }
        if self.dim_percent != base.dim_percent {
            target.dim_percent = self.dim_percent;
        }
        if self.screensaver_idle_secs != base.screensaver_idle_secs {
            target.screensaver_idle_secs = self.screensaver_idle_secs;
        }
        if self.screensaver_show_clock != base.screensaver_show_clock {
            target.screensaver_show_clock = self.screensaver_show_clock;
        }
        if self.import_resolution != base.import_resolution {
            target.import_resolution = self.import_resolution;
        }
        if self.transcode_crop_to_cover != base.transcode_crop_to_cover {
            target.transcode_crop_to_cover = self.transcode_crop_to_cover;
        }
        if self.transcode_bitrate_percent != base.transcode_bitrate_percent {
            target.transcode_bitrate_percent = self.transcode_bitrate_percent;
        }
        if self.battery_policy != base.battery_policy {
            target.battery_policy = self.battery_policy;
        }
        if self.occlusion_mode != base.occlusion_mode {
            target.occlusion_mode = self.occlusion_mode;
        }
        if self.hibernate_delay_secs != base.hibernate_delay_secs {
            target.hibernate_delay_secs = self.hibernate_delay_secs;
        }
        if self.hibernate_on_fullscreen != base.hibernate_on_fullscreen {
            target.hibernate_on_fullscreen = self.hibernate_on_fullscreen;
        }
        if self.pause_on_battery_saver != base.pause_on_battery_saver {
            target.pause_on_battery_saver = self.pause_on_battery_saver;
        }
        if self.sync_static_wallpaper != base.sync_static_wallpaper {
            target.sync_static_wallpaper = self.sync_static_wallpaper;
        }
        if self.original_static_wallpaper != base.original_static_wallpaper {
            target.original_static_wallpaper = self.original_static_wallpaper.clone();
        }
        if self.original_static_position != base.original_static_position {
            target.original_static_position = self.original_static_position;
        }
        if self.hotkeys_enabled != base.hotkeys_enabled {
            target.hotkeys_enabled = self.hotkeys_enabled;
        }
        if self.playlist_interval_mins != base.playlist_interval_mins {
            target.playlist_interval_mins = self.playlist_interval_mins;
        }
        if self.playlist_order != base.playlist_order {
            target.playlist_order = self.playlist_order;
        }
        if self.groups != base.groups {
            target.groups = self.groups.clone();
        }
        if self.active_group != base.active_group {
            target.active_group = self.active_group.clone();
        }
        if self.force_hibernate_apps != base.force_hibernate_apps {
            target.force_hibernate_apps = self.force_hibernate_apps.clone();
        }
        if self.ignore_occlusion_apps != base.ignore_occlusion_apps {
            target.ignore_occlusion_apps = self.ignore_occlusion_apps.clone();
        }
        if self.prefer_igpu != base.prefer_igpu {
            target.prefer_igpu = self.prefer_igpu;
        }
        if self.eco_qos != base.eco_qos {
            target.eco_qos = self.eco_qos;
        }
        if self.autostart != base.autostart {
            target.autostart = self.autostart;
        }
        if self.manual_paused != base.manual_paused {
            target.manual_paused = self.manual_paused;
        }
        if self.dismiss_install_banner != base.dismiss_install_banner {
            target.dismiss_install_banner = self.dismiss_install_banner;
        }
        target.usage_seconds = target.usage_seconds.max(self.usage_seconds);
        if self.star_prompt_dismissed != base.star_prompt_dismissed {
            target.star_prompt_dismissed = self.star_prompt_dismissed;
        }
        if self.star_prompt_next_secs != base.star_prompt_next_secs {
            target.star_prompt_next_secs = self.star_prompt_next_secs;
        }
        if self.default_wallpaper_seeded != base.default_wallpaper_seeded {
            target.default_wallpaper_seeded = self.default_wallpaper_seeded;
        }
        // Ensure active `video_path` always remains present in `library` after merge.
        if !target.video_path.is_empty() {
            let vp = target.video_path.clone();
            if !target.library.iter().any(|x| x.eq_ignore_ascii_case(&vp)) {
                target.add_to_library(&vp);
            }
        }
    }

    /// Saves ONLY the UI fields modified since `base` onto the latest on-disk config, then syncs
    /// both `self` and `base` to the freshly persisted merged state.
    pub fn save_diff_from(&mut self, base: &mut AppConfig) -> std::io::Result<()> {
        let _lock = ConfigFileLock::acquire();
        self.save_diff_from_at(&Self::config_path(), base)
    }

    pub fn save_diff_from_at(
        &mut self,
        path: &Path,
        base: &mut AppConfig,
    ) -> std::io::Result<()> {
        let mut disk = Self::load_from_path(path);
        self.merge_diff_onto(base, &mut disk);
        disk.config_rev = disk.config_rev.saturating_add(1);
        disk.save_to_path(path)?;
        *self = disk.clone();
        *base = disk;
        Ok(())
    }

    pub fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }

        let mut out = String::with_capacity(1536);
        out.push_str("# TinyFlow configuration (UTF-8 INI)\n");
        out.push_str(&format!("language={}\n", self.language.as_str()));
        out.push_str(&format!("ui_theme={}\n", self.ui_theme.as_str()));
        out.push_str(&format!(
            "custom_theme_accent={}\n",
            format_hex_rgb(self.custom_theme.accent_rgb)
        ));
        out.push_str(&format!(
            "custom_theme_surface={}\n",
            format_hex_rgb(self.custom_theme.surface_rgb)
        ));
        out.push_str(&format!(
            "custom_theme_mode={}\n",
            self.custom_theme.mode.as_str()
        ));
        out.push_str(&format!("ui_layout={}\n", self.ui_layout.as_str()));
        out.push_str(&format!("video_path={}\n", self.video_path));
        out.push_str(&format!("scale_mode={}\n", self.scale_mode.as_str()));
        out.push_str(&format!("playback_mode={}\n", self.playback_mode.as_str()));
        out.push_str(&format!("fps_cap={}\n", self.fps_cap));
        out.push_str(&format!("speed_percent={}\n", self.speed_percent));
        out.push_str(&format!("dim_percent={}\n", self.dim_percent));
        out.push_str(&format!(
            "screensaver_idle_secs={}\n",
            self.screensaver_idle_secs
        ));
        out.push_str(&format!(
            "screensaver_show_clock={}\n",
            bool_str(self.screensaver_show_clock)
        ));
        out.push_str(&format!(
            "import_resolution={}\n",
            self.import_resolution.as_str()
        ));
        out.push_str(&format!(
            "transcode_crop_to_cover={}\n",
            self.transcode_crop_to_cover
        ));
        out.push_str(&format!(
            "transcode_bitrate_percent={}\n",
            self.transcode_bitrate_percent
        ));
        out.push_str(&format!(
            "battery_policy={}\n",
            self.battery_policy.as_str()
        ));
        out.push_str(&format!(
            "occlusion_mode={}\n",
            self.occlusion_mode.as_str()
        ));
        out.push_str(&format!(
            "hibernate_delay_secs={}\n",
            self.hibernate_delay_secs
        ));
        out.push_str(&format!(
            "hibernate_on_fullscreen={}\n",
            bool_str(self.hibernate_on_fullscreen)
        ));
        out.push_str(&format!(
            "pause_on_battery_saver={}\n",
            bool_str(self.pause_on_battery_saver)
        ));
        out.push_str(&format!(
            "sync_static_wallpaper={}\n",
            bool_str(self.sync_static_wallpaper)
        ));
        if !self.original_static_wallpaper.is_empty() {
            out.push_str(&format!(
                "original_static_wallpaper={}\n",
                self.original_static_wallpaper
            ));
            out.push_str(&format!(
                "original_static_position={}\n",
                self.original_static_position
            ));
        }
        out.push_str(&format!(
            "hotkeys_enabled={}\n",
            bool_str(self.hotkeys_enabled)
        ));
        if self.playlist_interval_mins == PLAYLIST_ON_VIDEO_END {
            out.push_str("playlist_interval_mins=eof\n");
        } else {
            out.push_str(&format!(
                "playlist_interval_mins={}\n",
                self.playlist_interval_mins
            ));
        }
        out.push_str(&format!("playlist_order={}\n", self.playlist_order.as_str()));
        out.push_str(&format!("active_group={}\n", self.active_group));
        out.push_str(&format!(
            "force_hibernate_apps={}\n",
            self.force_hibernate_apps.join(",")
        ));
        out.push_str(&format!(
            "ignore_occlusion_apps={}\n",
            self.ignore_occlusion_apps.join(",")
        ));
        out.push_str(&format!("prefer_igpu={}\n", bool_str(self.prefer_igpu)));
        out.push_str(&format!("eco_qos={}\n", bool_str(self.eco_qos)));
        out.push_str(&format!("autostart={}\n", bool_str(self.autostart)));
        out.push_str(&format!(
            "manual_paused={}\n",
            bool_str(self.manual_paused)
        ));
        out.push_str(&format!(
            "dismiss_install_banner={}\n",
            bool_str(self.dismiss_install_banner)
        ));
        out.push_str(&format!("usage_seconds={}\n", self.usage_seconds));
        out.push_str(&format!(
            "star_prompt_dismissed={}\n",
            bool_str(self.star_prompt_dismissed)
        ));
        out.push_str(&format!(
            "star_prompt_next_secs={}\n",
            self.star_prompt_next_secs
        ));
        out.push_str(&format!(
            "default_wallpaper_seeded={}\n",
            bool_str(self.default_wallpaper_seeded)
        ));
        out.push_str(&format!("config_rev={}\n", self.config_rev));

        for item in &self.library {
            out.push_str(&format!("library={}\n", item));
        }
        for choices in self.adaptive_choices.values() {
            for (mode, selected) in choices {
                out.push_str(&format!("adaptive_choice={}|{}\n", mode.as_str(), selected));
            }
        }
        for (vpath, off) in &self.video_cover_offsets {
            if !vpath.is_empty() && *off != 50 {
                out.push_str(&format!("cover_offset={}|{}\n", vpath, (*off).min(100)));
            }
        }
        for (vpath, off) in &self.video_cover_offsets_y {
            if !vpath.is_empty() && *off != 50 {
                out.push_str(&format!("cover_offset_y={}|{}\n", vpath, (*off).min(100)));
            }
        }
        for group in &self.groups {
            let safe_name = group.name.replace(['|', '\r', '\n'], " ");
            out.push_str(&format!("group_def={}\n", safe_name));
            for v in &group.videos {
                out.push_str(&format!("group_item={}|{}\n", safe_name, v));
            }
        }

        write_text_atomic_with_backup(path, &out)?;
        Ok(())
    }

}

/// Atomically replaces `dst` with `src` using Windows `MoveFileExW(MOVEFILE_REPLACE_EXISTING)`,
/// retrying briefly across transient AV/reader sharing locks so concurrent Daemon/Settings access
/// never fails or leaves a zero-byte window.
pub fn atomic_replace_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    let src_h = HSTRING::from(src.as_os_str());
    let dst_h = HSTRING::from(dst.as_os_str());
    let mut last_err = None;
    for attempt in 0..4u32 {
        let ok = unsafe {
            MoveFileExW(
                &src_h,
                &dst_h,
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
            .is_ok()
        };
        if ok {
            return Ok(());
        }
        last_err = Some(std::io::Error::last_os_error());
        if attempt < 3 {
            std::thread::sleep(std::time::Duration::from_millis(25 * (attempt as u64 + 1)));
        }
    }
    let _ = fs::remove_file(src);
    Err(last_err.unwrap_or_else(|| std::io::Error::other("MoveFileExW failed")))
}

pub(super) fn config_backup_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".bak");
    PathBuf::from(os)
}

fn is_valid_config_text(text: &str) -> bool {
    !text.is_empty()
        && !text.contains('\0')
        && text.lines().any(|raw| {
            let line = raw.trim();
            !line.is_empty() && !line.starts_with('#') && line.contains('=')
        })
}

fn read_config_text_with_recovery(path: &Path) -> Option<String> {
    if let Ok(primary) = fs::read_to_string(path) {
        if is_valid_config_text(&primary) {
            return Some(primary);
        }
    }
    let bak = config_backup_path(path);
    if let Ok(backup) = fs::read_to_string(&bak) {
        if is_valid_config_text(&backup) {
            return Some(backup);
        }
    }
    None
}

/// Writes UTF-8 config text to a sibling temporary file with `sync_all()`, snapshots any existing
/// valid primary file into a rolling `.bak` backup, and atomically swaps into place.
pub fn write_text_atomic_with_backup(dst: &Path, content: &str) -> std::io::Result<()> {
    use std::io::Write;
    let dir = dst.parent().unwrap_or_else(|| Path::new("."));
    let fname = dst
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("config.ini");
    let pid = std::process::id();

    // Snapshot previous valid primary config into `.bak` before replacing.
    if let Ok(prev) = fs::read_to_string(dst) {
        if is_valid_config_text(&prev) {
            let bak = config_backup_path(dst);
            let bak_tmp = dir.join(format!("{}.{}.bak.tmp", fname, pid));
            if let Ok(mut bf) = fs::File::create(&bak_tmp) {
                if bf.write_all(prev.as_bytes()).is_ok() && bf.sync_all().is_ok() {
                    drop(bf);
                    let _ = atomic_replace_file(&bak_tmp, &bak);
                } else {
                    drop(bf);
                    let _ = fs::remove_file(&bak_tmp);
                }
            }
        }
    }

    let tmp = dir.join(format!("{}.{}.tmp", fname, pid));
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
    }
    atomic_replace_file(&tmp, dst)
}


fn parse_csv(s: &str) -> Vec<String> {
    s.split(',')
        .map(|x| x.trim().to_ascii_lowercase())
        .filter(|x| !x.is_empty())
        .collect()
}

fn parse_bool(s: &str, default: bool) -> bool {
    match s.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => default,
    }
}

fn bool_str(b: bool) -> &'static str {
    if b { "true" } else { "false" }
}

