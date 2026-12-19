use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::i18n::LanguageSetting;

/// Cumulative active usage threshold (1 hour) before gently prompting for a GitHub Star.
pub const STAR_PROMPT_USAGE_THRESHOLD_SECS: u64 = 3600;
/// Maximum distinct wallpaper families retained in `config.library` (prevents derived copies from
/// evicting user wallpapers under a small raw-entry cap).
const MAX_LIBRARY_FAMILIES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScaleMode {
    Cover,
    Contain,
    Stretch,
}

impl ScaleMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cover => "cover",
            Self::Contain => "contain",
            Self::Stretch => "stretch",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "contain" => Self::Contain,
            "stretch" => Self::Stretch,
            _ => Self::Cover,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OcclusionMode {
    SmartPerMonitor,
    MaximizedOnly,
    Never,
}

impl OcclusionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SmartPerMonitor => "smart",
            Self::MaximizedOnly => "maximized",
            Self::Never => "never",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "maximized" => Self::MaximizedOnly,
            "never" => Self::Never,
            _ => Self::SmartPerMonitor,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryPolicy {
    Pause,
    Fps24,
    Fps30,
    Fps60,
    Native,
}

impl BatteryPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::Fps24 => "fps24",
            Self::Fps30 => "fps30",
            Self::Fps60 => "fps60",
            Self::Native => "native",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "pause" => Self::Pause,
            "fps24" | "24" => Self::Fps24,
            "fps60" | "60" => Self::Fps60,
            "native" | "normal" | "0" => Self::Native,
            _ => Self::Fps30,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PlaybackMode {
    LowUsage,
    #[default]
    Balanced,
    HighFidelity,
}

impl PlaybackMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LowUsage => "low_usage",
            Self::Balanced => "balanced",
            Self::HighFidelity => "high_fidelity",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "low_usage" => Self::LowUsage,
            "high_fidelity" => Self::HighFidelity,
            _ => Self::Balanced,
        }
    }

    pub fn fps_cap(self) -> u32 {
        match self {
            Self::LowUsage => 30,
            Self::Balanced => 60,
            Self::HighFidelity => 0,
        }
    }

    pub fn battery_policy(self) -> BatteryPolicy {
        match self {
            Self::LowUsage | Self::Balanced => BatteryPolicy::Fps30,
            Self::HighFidelity => BatteryPolicy::Native,
        }
    }
}

/// Sentinel values for `AppConfig::playlist_interval_mins`.
pub const PLAYLIST_ON_VIDEO_END: u32 = 1;
pub const PLAYLIST_ON_BOOT: u32 = 1440;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiThemeStyle {
    Warm,
    Ocean,
    Win11,
    Custom,
}

impl UiThemeStyle {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Warm => "warm",
            Self::Ocean => "ocean",
            Self::Win11 => "win11",
            Self::Custom => "custom",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "warm" | "sunset" | "gemini" => Self::Warm,
            "ocean" | "cool" | "blue" => Self::Ocean,
            "custom" => Self::Custom,
            "win11" | "native" | "system" | "classic" => Self::Win11,
            _ => Self::Win11,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CustomThemeMode {
    Auto,
    Dark,
    Light,
}

impl CustomThemeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "dark" => Self::Dark,
            "light" => Self::Light,
            _ => Self::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CustomThemeSpec {
    pub accent_rgb: u32,
    pub surface_rgb: u32,
    pub mode: CustomThemeMode,
}

impl Default for CustomThemeSpec {
    fn default() -> Self {
        Self {
            accent_rgb: 0x8AB4F8,
            surface_rgb: 0x1B1D22,
            mode: CustomThemeMode::Auto,
        }
    }
}

/// Parses `#RRGGBB`, `RRGGBB`, `#RGB`, or `RGB` hex strings into `0x00RRGGBB`.
pub fn parse_hex_rgb(s: &str) -> Option<u32> {
    let hex = s.trim().strip_prefix('#').unwrap_or_else(|| s.trim());
    match hex.len() {
        6 => u32::from_str_radix(hex, 16)
            .ok()
            .map(|v| v & 0x00FF_FFFF),
        3 => {
            let v = u32::from_str_radix(hex, 16).ok()?;
            let r = (v >> 8) & 0xF;
            let g = (v >> 4) & 0xF;
            let b = v & 0xF;
            Some(((r * 17) << 16) | ((g * 17) << 8) | (b * 17))
        }
        _ => None,
    }
}

pub fn format_hex_rgb(rgb: u32) -> String {
    format!("#{:06X}", rgb & 0x00FF_FFFF)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaylistOrder {
    Sequential,
    Random,
}

impl PlaylistOrder {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sequential => "sequential",
            Self::Random => "random",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "random" | "shuffle" => Self::Random,
            _ => Self::Sequential,
        }
    }
}

/// Target resolution compression preset when importing or converting wallpaper resources into H.264 MP4.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ImportResolution {
    P720,
    P1080,
    #[default]
    P1440,
    Original,
}

impl ImportResolution {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::P720 => "720p",
            Self::P1080 => "1080p",
            Self::P1440 => "1440p",
            Self::Original => "original",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "720" | "720p" | "hd" => Self::P720,
            "1080" | "1080p" | "fhd" => Self::P1080,
            "original" | "orig" | "native" | "source" | "4k" => Self::Original,
            _ => Self::P1440,
        }
    }

    pub fn file_tag(self) -> &'static str {
        match self {
            Self::P720 => "720p",
            Self::P1080 => "1080p",
            Self::P1440 => "2k",
            Self::Original => "orig",
        }
    }

    /// Orientation-agnostic `(long_edge, short_edge)` cap, or `None` to preserve source resolution.
    pub fn caps(self) -> Option<(u32, u32)> {
        match self {
            Self::P720 => Some((1280, 720)),
            Self::P1080 => Some((1920, 1080)),
            Self::P1440 => Some((2560, 1440)),
            Self::Original => None,
        }
    }
}

/// Wallpapers & System page layout style selectable in System & Diag.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum UiLayout {
    #[default]
    Grid,
    List,
}

impl UiLayout {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Grid => "grid",
            Self::List => "list",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "list" | "rows" | "compact" => Self::List,
            _ => Self::Grid,
        }
    }
}

/// A user-created named wallpaper video group whose playback sequence strictly follows
/// the order in which the user checked videos from the library (`#1 → #2 → #3...`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoGroup {
    pub name: String,
    pub videos: Vec<String>,
}

/// The user's playback choices when an asynchronous import or compression started.
#[derive(PartialEq, Eq)]
pub struct PlaybackSelection {
    mode: PlaybackMode,
    path: String,
    paused: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AppConfig {
    /// UI & tray language (`Auto` detects system language on startup; user can switch manually anytime).
    pub language: LanguageSetting,
    /// Visual theme (`Win11` = Antigravity palette, `Warm` = sunset prism, `Ocean` = cool glass, `Custom` = user hex palette).
    pub ui_theme: UiThemeStyle,
    /// User-customized accent & surface tint colors plus dark/light appearance mode.
    pub custom_theme: CustomThemeSpec,
    /// Layout style for Wallpapers & System diagnostics (`Grid` cards or `List` rows).
    pub ui_layout: UiLayout,
    /// Active wallpaper video path rendered on the primary monitor.
    pub video_path: String,
    /// Saved local video wallpaper library paths.
    pub library: Vec<String>,
    /// Last native-resolution choice for each wallpaper family and tested mode.
    pub(crate) adaptive_choices: BTreeMap<String, BTreeMap<PlaybackMode, String>>,
    /// Aspect ratio scaling mode.
    pub scale_mode: ScaleMode,
    /// Per-wallpaper horizontal Cover framing offsets (`(video_path, 0..=100)`, default `50` = center;
    /// `0` = far left, `100` = far right). Stored independently per video path so switching wallpapers
    /// automatically restores each video's own framing.
    pub video_cover_offsets: Vec<(String, u8)>,
    /// Per-wallpaper vertical Cover framing offsets (`(video_path, 0..=100)`, default `50` = center;
    /// `0` = top, `100` = bottom) for portrait/tall videos.
    pub video_cover_offsets_y: Vec<(String, u8)>,
    pub playback_mode: PlaybackMode,
    /// Active FPS cap (0 = follow native video FPS, 24, 30, 60).
    pub fps_cap: u32,
    /// Playback speed multiplier (50 = 0.5x, 75 = 0.75x, 100 = 1.0x, 125 = 1.25x).
    pub speed_percent: u32,
    /// Zero-shader dim scrim opacity (0..=60 percent) to improve desktop icon text legibility.
    pub dim_percent: u8,
    /// Idle seconds before seamlessly launching the same-timeline macOS-style dynamic screensaver (0 = off).
    pub screensaver_idle_secs: u32,
    /// Show a minimal translucent clock + date overlay on top of the dynamic screensaver.
    pub screensaver_show_clock: bool,
    /// Built-in MP4 conversion & resolution compression target applied when importing or optimizing videos.
    pub import_resolution: ImportResolution,
    /// When true (opt-in, default false), offline MP4 transcoding/compression in Cover mode crops
    /// off-screen pixels outside the user's primary monitor viewport before scaling & encoding.
    pub transcode_crop_to_cover: bool,
    /// Optional downward-only bitrate percentage relative to the source video (`0` = Auto,
    /// `10..=95` = target percentage of original bitrate so copies never bloat larger than source).
    pub transcode_bitrate_percent: u8,
    /// Behavior when running on battery power.
    pub battery_policy: BatteryPolicy,
    /// Window occlusion detection mode.
    pub occlusion_mode: OcclusionMode,
    /// Seconds of full occlusion before releasing decoder & trimming VRAM (0 = never).
    pub hibernate_delay_secs: u32,
    /// Immediately hibernate & trim VRAM when an exclusive fullscreen app/game is running.
    pub hibernate_on_fullscreen: bool,
    /// Pause wallpaper when Windows 11 Battery Saver (Energy Saver) is active.
    pub pause_on_battery_saver: bool,
    /// Sync video frame 0 to the underlying Windows static wallpaper to prevent flash on Hibernate/Wake.
    pub sync_static_wallpaper: bool,
    /// Backed-up path of the user's original Windows static wallpaper (restored on disable/uninstall).
    pub original_static_wallpaper: String,
    /// Backed-up `DESKTOP_WALLPAPER_POSITION` enum value (`-1` = unset).
    pub original_static_position: i32,
    /// Register global hotkeys (`Ctrl+Alt+Shift+P` pause, `Ctrl+Alt+Shift+N` next).
    pub hotkeys_enabled: bool,
    /// Automatic playlist rotation trigger (0 = off, 1 = on video end, 5/15/30/60 = mins, 1440 = on boot).
    pub playlist_interval_mins: u32,
    /// Playback order for the active video group (`Sequential` in checked order or fair `Random` shuffle).
    pub playlist_order: PlaylistOrder,
    /// User-created named wallpaper video groups (each stores videos in exact check-in order).
    pub groups: Vec<VideoGroup>,
    /// Name of the currently selected/active video group (`""` = single-wallpaper mode).
    pub active_group: String,
    /// Process basenames that force immediate VRAM hibernate even when windowed (e.g. `blender.exe`).
    pub force_hibernate_apps: Vec<String>,
    /// Process basenames ignored by occlusion detection (e.g. `rainmeter.exe`).
    pub ignore_occlusion_apps: Vec<String>,
    /// Prefer minimum-power adapter (iGPU) to keep dGPU in D3cold.
    pub prefer_igpu: bool,
    /// Enable Windows 11 EcoQoS (Efficiency Mode / E-core scheduling).
    pub eco_qos: bool,
    /// Launch automatically on Windows sign-in.
    pub autostart: bool,
    /// User manual pause toggle.
    pub manual_paused: bool,
    /// Hide the portable-mode install prompt banner after user dismisses it.
    pub dismiss_install_banner: bool,
    /// Cumulative active usage duration in seconds across sessions.
    pub usage_seconds: u64,
    /// Permanently suppress the GitHub Star modal (after user starred or chose "Don't ask again").
    pub star_prompt_dismissed: bool,
    /// Cumulative `usage_seconds` threshold at which to show the GitHub Star prompt next time Settings opens.
    pub star_prompt_next_secs: u64,
    /// True once the built-in 2K default wallpaper has been extracted & offered (respects user removal afterwards).
    pub default_wallpaper_seeded: bool,
    /// Monotonic configuration revision incremented on every merged write (detects concurrent edits).
    pub config_rev: u64,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            language: LanguageSetting::Auto,
            ui_theme: UiThemeStyle::Win11,
            custom_theme: CustomThemeSpec::default(),
            ui_layout: UiLayout::Grid,
            video_path: String::new(),
            library: Vec::new(),
            adaptive_choices: BTreeMap::new(),
            scale_mode: ScaleMode::Cover,
            video_cover_offsets: Vec::new(),
            video_cover_offsets_y: Vec::new(),
            playback_mode: PlaybackMode::default(),
            fps_cap: PlaybackMode::default().fps_cap(),
            speed_percent: 100,
            dim_percent: 0,
            screensaver_idle_secs: 0,
            screensaver_show_clock: false,
            import_resolution: ImportResolution::P1440,
            transcode_crop_to_cover: false,
            transcode_bitrate_percent: 0,
            battery_policy: PlaybackMode::default().battery_policy(),
            occlusion_mode: OcclusionMode::SmartPerMonitor,
            hibernate_delay_secs: 15,
            hibernate_on_fullscreen: true,
            pause_on_battery_saver: true,
            sync_static_wallpaper: true,
            original_static_wallpaper: String::new(),
            original_static_position: -1,
            hotkeys_enabled: true,
            playlist_interval_mins: 0,
            playlist_order: PlaylistOrder::Sequential,
            groups: Vec::new(),
            active_group: String::new(),
            force_hibernate_apps: Vec::new(),
            ignore_occlusion_apps: vec![
                "rainmeter.exe".to_string(),
                "translucenttb.exe".to_string(),
            ],
            prefer_igpu: true,
            eco_qos: true,
            autostart: false,
            manual_paused: false,
            dismiss_install_banner: false,
            usage_seconds: 0,
            star_prompt_dismissed: false,
            star_prompt_next_secs: STAR_PROMPT_USAGE_THRESHOLD_SECS,
            default_wallpaper_seeded: false,
            config_rev: 0,
        }
    }
}

impl AppConfig {
    /// Selecting a preset applies its defaults once. Manual limits can then be tuned independently.
    pub fn select_playback_mode(&mut self, mode: PlaybackMode) {
        self.playback_mode = mode;
        self.fps_cap = mode.fps_cap();
        if self.battery_policy != BatteryPolicy::Pause {
            self.battery_policy = mode.battery_policy();
        }
        // An explicit playlist contains exact paths chosen by the user.
        if !self.video_path.is_empty() && self.active_group_video_order(&self.video_path).is_none() {
            if let Some(path) = crate::player::transcode::preferred_sibling(self, &self.video_path) {
                self.video_path = path;
            }
        }
    }

    /// A cached preferred copy may have been removed since the library was drawn.
    pub fn available_variant(&self, selected: String) -> Option<String> {
        if Path::new(&selected).is_file() {
            Some(selected)
        } else {
            crate::player::transcode::preferred_sibling(self, &selected)
        }
    }

    pub fn playback_selection(&self) -> PlaybackSelection {
        PlaybackSelection {
            mode: self.playback_mode,
            path: self.video_path.clone(),
            paused: self.manual_paused,
        }
    }

    pub(super) fn remember_adaptive_choice(&mut self, mode: PlaybackMode, path: &str) {
        let key = crate::player::transcode::wallpaper_family_key(Path::new(path));
        self.adaptive_choices.entry(key).or_default().insert(mode, path.to_string());
    }

    pub fn finish_adaptive_job(
        &mut self,
        source: &str,
        paths: &[PathBuf],
        initial: &PlaybackSelection,
    ) -> bool {
        let [selected] = paths else { return false };
        if !self.library.iter().any(|p| p.eq_ignore_ascii_case(source)) {
            return false;
        }
        // A mode change during the job must not certify this copy for the new mode.
        self.remember_adaptive_choice(initial.mode, &selected.to_string_lossy());
        self.finish_video_job(paths, initial, true)
    }

    pub fn forget_adaptive_choices(&mut self, path: &Path) {
        use crate::player::transcode::{classify_copy_variant, wallpaper_family_key, CopyVariantKind};
        if matches!(classify_copy_variant(path), CopyVariantKind::Source | CopyVariantKind::OrigLowVram) {
            self.adaptive_choices.remove(&wallpaper_family_key(path));
        }
    }

    /// Always keep finished files. Only apply them or suggest compression while
    /// the job still corresponds to the current playback selection.
    pub fn finish_video_job(
        &mut self,
        paths: &[PathBuf],
        initial: &PlaybackSelection,
        apply_first: bool,
    ) -> bool {
        for path in paths {
            self.add_to_library(&path.to_string_lossy());
        }
        if self.playback_selection() != *initial {
            return false;
        }
        if apply_first {
            let Some(first) = paths.first().filter(|path| path.is_file()) else {
                return false;
            };
            self.video_path = first.to_string_lossy().into_owned();
            self.manual_paused = false;
        }
        true
    }

    pub fn suggested_resolution(&self) -> Option<ImportResolution> {
        use ImportResolution::*;
        match (self.playback_mode, self.import_resolution) {
            (PlaybackMode::HighFidelity, _) => None,
            (_, P720) => Some(P720),
            (PlaybackMode::LowUsage, _) | (_, P1080) => Some(P1080),
            _ => Some(P1440),
        }
    }

    /// Returns true if cumulative active usage has reached the GitHub Star prompt threshold
    /// and the user has neither starred nor permanently dismissed the prompt.
    pub fn should_show_star_prompt(&self, live_usage_secs: u64) -> bool {
        if self.star_prompt_dismissed {
            return false;
        }
        let effective = self.usage_seconds.max(live_usage_secs);
        let threshold = self
            .star_prompt_next_secs
            .max(STAR_PROMPT_USAGE_THRESHOLD_SECS);
        effective >= threshold
    }

    /// Snoozes the GitHub Star prompt until the user accumulates another hour of active usage.
    pub fn snooze_star_prompt(&mut self, live_usage_secs: u64) {
        let effective = self.usage_seconds.max(live_usage_secs);
        self.usage_seconds = effective;
        self.star_prompt_next_secs = effective.saturating_add(STAR_PROMPT_USAGE_THRESHOLD_SECS);
    }

    pub fn add_to_library(&mut self, path: &str) {
        if path.is_empty() {
            return;
        }
        if !self.library.iter().any(|x| x.eq_ignore_ascii_case(path)) {
            self.library.insert(0, path.to_string());
            self.trim_library_to_family_cap(MAX_LIBRARY_FAMILIES);
        }
    }

    /// Keeps up to `max_families` distinct wallpaper families in `library` (preserving all sibling
    /// derived variants of each kept family so creating `_2k`/`_1080p` copies never evicts older
    /// user wallpapers).
    fn trim_library_to_family_cap(&mut self, max_families: usize) {
        if self.library.len() <= max_families {
            return;
        }
        let mut seen: Vec<String> = Vec::with_capacity(max_families);
        let mut keep: Vec<String> = Vec::with_capacity(self.library.len());
        for p in &self.library {
            let key = crate::player::transcode::wallpaper_family_key(Path::new(p));
            if seen.iter().any(|k| k == &key) {
                keep.push(p.clone());
            } else if seen.len() < max_families {
                seen.push(key);
                keep.push(p.clone());
            }
        }
        self.library = keep;
        self.adaptive_choices.retain(|key, _| seen.contains(key));
    }

    /// Returns the horizontal Cover framing offset (`0..=100`, default `50`) for `path`,
    /// inheriting from same-family sibling variants (e.g. raw source <-> `_2k` copy) automatically.
    pub fn cover_offset_for(&self, path: &str) -> u8 {
        if path.is_empty() {
            return 50;
        }
        if let Some((_, off)) = self
            .video_cover_offsets
            .iter()
            .find(|(p, _)| p.eq_ignore_ascii_case(path))
        {
            return (*off).min(100);
        }
        let target_key = crate::player::transcode::wallpaper_family_key(Path::new(path));
        self.video_cover_offsets
            .iter()
            .find(|(p, _)| {
                crate::player::transcode::wallpaper_family_key(Path::new(p)) == target_key
            })
            .map(|(_, off)| (*off).min(100))
            .unwrap_or(50)
    }

    /// Returns the horizontal Cover framing offset for the currently active wallpaper.
    pub fn active_cover_offset_x(&self) -> u8 {
        self.cover_offset_for(&self.video_path)
    }

    /// Saves a horizontal Cover framing offset (`0..=100`) for `path` (synchronized cleanly across
    /// folded sibling variants in the same wallpaper family). Setting back to `50` removes the entry.
    pub fn set_cover_offset_for(&mut self, path: &str, offset: u8) {
        if path.is_empty() {
            return;
        }
        let clamped = offset.min(100);
        let target_key = crate::player::transcode::wallpaper_family_key(Path::new(path));
        self.video_cover_offsets.retain(|(p, _)| {
            !p.eq_ignore_ascii_case(path)
                && crate::player::transcode::wallpaper_family_key(Path::new(p)) != target_key
        });
        if clamped != 50 {
            self.video_cover_offsets.push((path.to_string(), clamped));
        }
    }

    /// Returns the vertical Cover framing offset (`0..=100`, default `50`) for portrait/tall `path`,
    /// inheriting across folded sibling variants in the same wallpaper family.
    pub fn cover_offset_y_for(&self, path: &str) -> u8 {
        if path.is_empty() {
            return 50;
        }
        if let Some((_, off)) = self
            .video_cover_offsets_y
            .iter()
            .find(|(p, _)| p.eq_ignore_ascii_case(path))
        {
            return (*off).min(100);
        }
        let target_key = crate::player::transcode::wallpaper_family_key(Path::new(path));
        self.video_cover_offsets_y
            .iter()
            .find(|(p, _)| {
                crate::player::transcode::wallpaper_family_key(Path::new(p)) == target_key
            })
            .map(|(_, off)| (*off).min(100))
            .unwrap_or(50)
    }

    /// Returns the vertical Cover framing offset for the currently active wallpaper.
    pub fn active_cover_offset_y(&self) -> u8 {
        self.cover_offset_y_for(&self.video_path)
    }

    /// Saves a vertical Cover framing offset (`0..=100`) for `path` (synchronized across folded
    /// sibling variants). Setting back to `50` removes the entry.
    pub fn set_cover_offset_y_for(&mut self, path: &str, offset: u8) {
        if path.is_empty() {
            return;
        }
        let clamped = offset.min(100);
        let target_key = crate::player::transcode::wallpaper_family_key(Path::new(path));
        self.video_cover_offsets_y.retain(|(p, _)| {
            !p.eq_ignore_ascii_case(path)
                && crate::player::transcode::wallpaper_family_key(Path::new(p)) != target_key
        });
        if clamped != 50 {
            self.video_cover_offsets_y.push((path.to_string(), clamped));
        }
    }

    pub fn remove_from_library(&mut self, path: &str) {
        self.forget_adaptive_choices(Path::new(path));
        self.library.retain(|x| !x.eq_ignore_ascii_case(path));
        // Config merging always re-adds the active path to the library.
        if self.video_path.eq_ignore_ascii_case(path) {
            self.video_path = self.library.first().cloned().unwrap_or_default();
        }
        self.video_cover_offsets
            .retain(|(p, _)| !p.eq_ignore_ascii_case(path));
        self.video_cover_offsets_y
            .retain(|(p, _)| !p.eq_ignore_ascii_case(path));
        for g in &mut self.groups {
            g.videos.retain(|x| !x.eq_ignore_ascii_case(path));
        }
    }

    pub fn prune_missing_library(&mut self) -> usize {
        let before = self.library.len();
        let mut missing = Vec::new();
        self.library.retain(|p| {
            let exists = Path::new(p).exists();
            if !exists {
                missing.push(p.clone());
            }
            exists
        });
        for path in missing {
            self.forget_adaptive_choices(Path::new(&path));
            if self.video_path.eq_ignore_ascii_case(&path) {
                self.video_path = self.library.first().cloned().unwrap_or_default();
            }
        }
        self.video_cover_offsets
            .retain(|(p, _)| Path::new(p).exists());
        self.video_cover_offsets_y
            .retain(|(p, _)| Path::new(p).exists());
        for g in &mut self.groups {
            g.videos.retain(|p| Path::new(p).exists());
        }
        before.saturating_sub(self.library.len())
    }

    /// Creates a new uniquely named video group (`{prefix} 1`, `{prefix} 2`, ...) and selects it.
    pub fn create_group(&mut self, prefix: &str) -> String {
        let base = if prefix.trim().is_empty() {
            "Group"
        } else {
            prefix.trim()
        };
        let mut idx = 1usize;
        let name = loop {
            let candidate = format!("{} {}", base, idx);
            if !self.groups.iter().any(|g| g.name == candidate) {
                break candidate;
            }
            idx += 1;
        };
        self.groups.push(VideoGroup {
            name: name.clone(),
            videos: Vec::new(),
        });
        self.active_group = name.clone();
        name
    }

    pub fn delete_group(&mut self, name: &str) {
        self.groups.retain(|g| g.name != name);
        if self.active_group == name {
            self.active_group.clear();
        }
    }

    pub fn active_group_ref(&self) -> Option<&VideoGroup> {
        if self.active_group.is_empty() {
            return None;
        }
        self.groups.iter().find(|g| g.name == self.active_group)
    }

    /// Returns the 1-based playback order (`1, 2, 3...`) of `path` inside the currently active group.
    pub fn active_group_video_order(&self, path: &str) -> Option<usize> {
        let g = self.active_group_ref()?;
        g.videos
            .iter()
            .position(|x| x.eq_ignore_ascii_case(path))
            .map(|i| i + 1)
    }

    /// Toggles `path` inside the currently active group, appending to the tail when checked so
    /// the exact check-in order determines playback order (`#1 → #2 → #3...`).
    /// Returns `Some(order_1_based)` when checked, or `None` when unchecked.
    pub fn toggle_video_in_active_group(&mut self, path: &str) -> Option<usize> {
        if path.is_empty() || self.active_group.is_empty() {
            return None;
        }
        self.add_to_library(path);
        let active_name = self.active_group.clone();
        let g = self.groups.iter_mut().find(|g| g.name == active_name)?;
        if let Some(pos) = g.videos.iter().position(|x| x.eq_ignore_ascii_case(path)) {
            g.videos.remove(pos);
            None
        } else {
            g.videos.push(path.to_string());
            Some(g.videos.len())
        }
    }

    pub fn clear_active_group_videos(&mut self) {
        let active_name = self.active_group.clone();
        if let Some(g) = self.groups.iter_mut().find(|g| g.name == active_name) {
            g.videos.clear();
        }
    }

    /// Returns the active playlist pool strictly from the selected `active_group` (in exact
    /// check-in order). When no group is selected (`active_group == ""`), returns empty so
    /// single-wallpaper mode never unexpectedly rotates unchecked videos.
    pub fn active_playlist_pool(&self) -> Vec<String> {
        let Some(g) = self.active_group_ref() else {
            return Vec::new();
        };
        let existing: Vec<String> = g
            .videos
            .iter()
            .filter(|p| Path::new(p).exists())
            .cloned()
            .collect();
        if !existing.is_empty() {
            existing
        } else {
            g.videos.clone()
        }
    }

    /// Candidate pool for manual "Next Wallpaper" (tray / hotkey): uses the active group when
    /// selected, otherwise folds the library by wallpaper family so switching never repeats
    /// sibling variants and respects the active playback mode.
    pub fn manual_next_pool(&self) -> Vec<String> {
        let group_pool = self.active_playlist_pool();
        if !group_pool.is_empty() {
            return group_pool;
        }
        let existing: Vec<String> = self
            .library
            .iter()
            .filter(|p| Path::new(p).exists())
            .cloned()
            .collect();
        let base = if !existing.is_empty() {
            existing
        } else {
            self.library.clone()
        };
        self.families_in(&base)
            .into_iter()
            .map(|f| f.active_path)
            .collect()
    }
}

pub fn is_mp4_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"))
}

pub fn is_supported_video_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "mp4" | "m4v" | "mov" | "wmv" | "mkv" | "avi" | "webm"
    )
}

