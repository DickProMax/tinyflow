use std::fs;
use std::path::{Path, PathBuf};

use windows::core::{w, Interface, BSTR, HSTRING, PCWSTR, VARIANT};
use windows::Win32::Foundation::{VARIANT_FALSE, VARIANT_TRUE};
use windows::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE,
    REG_SZ,
};
use windows::Win32::System::TaskScheduler::{
    IExecAction, ILogonTrigger, ITaskService, TaskScheduler, TASK_ACTION_EXEC,
    TASK_CREATE_OR_UPDATE, TASK_INSTANCES_IGNORE_NEW, TASK_LOGON_INTERACTIVE_TOKEN,
    TASK_RUNLEVEL_LUA, TASK_TRIGGER_LOGON,
};

use crate::i18n::LanguageSetting;

/// Cumulative active usage threshold (1 hour) before gently prompting for a GitHub Star.
pub const STAR_PROMPT_USAGE_THRESHOLD_SECS: u64 = 3600;
/// Filename for the extracted 2K seamless-loop default wallpaper in `%LOCALAPPDATA%\TinyFlow`.
pub const DEFAULT_WALLPAPER_FILENAME: &str = "TinyFlow_Sunset_Waves_2K.mp4";
/// 8-byte magic at the end of a self-extracting TinyFlow PE overlay trailer (`[MP4][u64 len][MAGIC]`).
/// Kept outside PE sections so Windows `SEC_IMAGE` loader never maps the 26.9 MB payload into RAM!
pub const TRAILER_MAGIC: &[u8; 8] = b"TFLWMP4\x01";
pub const TRAILER_FOOTER_LEN: u64 = 16;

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

/// Sentinel values for `AppConfig::playlist_interval_mins`.
pub const PLAYLIST_ON_VIDEO_END: u32 = 1;
pub const PLAYLIST_ON_BOOT: u32 = 1440;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiThemeStyle {
    Warm,
    Ocean,
    Win11,
}

impl UiThemeStyle {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Warm => "warm",
            Self::Ocean => "ocean",
            Self::Win11 => "win11",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "ocean" | "cool" | "blue" => Self::Ocean,
            "win11" | "native" | "system" | "classic" => Self::Win11,
            _ => Self::Warm,
        }
    }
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportResolution {
    P720,
    P1080,
    P1440,
    Original,
}

impl Default for ImportResolution {
    fn default() -> Self {
        Self::P1440
    }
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiLayout {
    Grid,
    List,
}

impl Default for UiLayout {
    fn default() -> Self {
        Self::Grid
    }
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

#[derive(Debug, Clone, PartialEq)]
pub struct AppConfig {
    /// UI & tray language (`Auto` detects system language on startup; user can switch manually anytime).
    pub language: LanguageSetting,
    /// Visual gradient theme (`Warm` = Gemini-inspired sunset prism, `Ocean` = cool flowing-water blue).
    pub ui_theme: UiThemeStyle,
    /// Layout style for Wallpapers & System diagnostics (`Grid` cards or `List` rows).
    pub ui_layout: UiLayout,
    /// Active wallpaper video path rendered on the primary monitor.
    pub video_path: String,
    /// Saved local video wallpaper library paths.
    pub library: Vec<String>,
    /// Aspect ratio scaling mode.
    pub scale_mode: ScaleMode,
    /// Per-wallpaper horizontal Cover framing offsets (`(video_path, 0..=100)`, default `50` = center;
    /// `0` = far left, `100` = far right). Stored independently per video path so switching wallpapers
    /// automatically restores each video's own framing.
    pub video_cover_offsets: Vec<(String, u8)>,
    /// Active FPS cap (0 = follow native video FPS, 24, 30, 60).
    pub fps_cap: u32,
    /// Playback speed multiplier (50 = 0.5x, 75 = 0.75x, 100 = 1.0x, 125 = 1.25x).
    pub speed_percent: u32,
    /// Zero-shader dim scrim opacity (0..=60 percent) to improve desktop icon text legibility.
    pub dim_percent: u8,
    /// Idle minutes before seamlessly launching the same-timeline macOS-style dynamic screensaver (0 = off).
    pub screensaver_idle_mins: u32,
    /// Built-in MP4 conversion & resolution compression target applied when importing or optimizing videos.
    pub import_resolution: ImportResolution,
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
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            language: LanguageSetting::Auto,
            ui_theme: UiThemeStyle::Warm,
            ui_layout: UiLayout::Grid,
            video_path: String::new(),
            library: Vec::new(),
            scale_mode: ScaleMode::Cover,
            video_cover_offsets: Vec::new(),
            fps_cap: 60,
            speed_percent: 100,
            dim_percent: 0,
            screensaver_idle_mins: 0,
            import_resolution: ImportResolution::P1440,
            battery_policy: BatteryPolicy::Fps60,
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

    /// Path where the built-in 2K seamless-loop default wallpaper is extracted on disk.
    pub fn default_wallpaper_path() -> PathBuf {
        Self::config_dir().join(DEFAULT_WALLPAPER_FILENAME)
    }

    /// Extracts the built-in 2K seamless-loop default wallpaper into `%LOCALAPPDATA%\TinyFlow`
    /// using streaming 64 KB I/O from the PE self-extracting overlay trailer (zero `.rdata` mapping!).
    /// Falls back to `./assets/default_sunset_waves_2k.mp4` during unpacked local `cargo run` sessions.
    pub fn ensure_default_wallpaper_file() -> Option<String> {
        let dir = Self::config_dir();
        fs::create_dir_all(&dir).ok()?;
        let dst = Self::default_wallpaper_path();

        // 1. If running from a self-extracting release binary with a PE trailer, stream-extract
        //    whenever missing or when an upgraded release carries a refreshed payload size.
        if let Ok(exe) = std::env::current_exe() {
            if inspect_exe_trailer(&exe).is_some() {
                if extract_trailer_to_file(&exe, &dst).is_ok() {
                    return Some(dst.to_string_lossy().to_string());
                }
            }
        }

        // 2. Installed stripped binary (< 800 KB): on-disk default MP4 was already extracted prior to stripping.
        if let Ok(meta) = fs::metadata(&dst) {
            if meta.len() > 4096 {
                return Some(dst.to_string_lossy().to_string());
            }
        }

        // 3. Unpacked local dev fallback (`cargo run` from workspace root).
        let dev_asset = Path::new("assets").join("default_sunset_waves_2k.mp4");
        if dev_asset.is_file() {
            let tmp = dir.join(format!(
                "{}.{}.tmp",
                DEFAULT_WALLPAPER_FILENAME,
                std::process::id()
            ));
            if stream_copy_n(&dev_asset, 0, fs::metadata(&dev_asset).ok()?.len(), &tmp).is_ok()
                && atomic_replace_file(&tmp, &dst).is_ok()
            {
                return Some(dst.to_string_lossy().to_string());
            }
        }

        None
    }

    /// Seeds the built-in 2K default wallpaper once (or whenever both active video and library are empty).
    /// Existing users keep their current active wallpaper untouched while receiving the built-in
    /// 2K loop in their library; if they later remove it, `default_wallpaper_seeded` prevents re-adding.
    /// If the built-in wallpaper is still present in the library/active slot, upgrades automatically
    /// refresh the on-disk file when the embedded asset changes.
    pub fn seed_builtin_default_wallpaper(&mut self) -> bool {
        let completely_empty = self.video_path.is_empty() && self.library.is_empty();
        let default_str = Self::default_wallpaper_path().to_string_lossy().to_string();
        let referenced = self.video_path.eq_ignore_ascii_case(&default_str)
            || self
                .library
                .iter()
                .any(|p| p.eq_ignore_ascii_case(&default_str));

        if self.default_wallpaper_seeded && !completely_empty {
            if referenced {
                let _ = Self::ensure_default_wallpaper_file();
            }
            return false;
        }
        let Some(path) = Self::ensure_default_wallpaper_file() else {
            return false;
        };
        let mut changed = false;
        if !self.default_wallpaper_seeded {
            self.default_wallpaper_seeded = true;
            changed = true;
        }
        if !self.library.iter().any(|p| p.eq_ignore_ascii_case(&path)) {
            self.library.push(path.clone());
            changed = true;
        }
        if self.video_path.is_empty() {
            self.video_path = path;
            changed = true;
        }
        changed
    }

    pub fn load() -> Self {
        Self::load_from_path(&Self::config_path())
    }

    pub fn load_from_path(path: &Path) -> Self {
        let mut cfg = Self::default();
        let mut ignore_loaded = false;
        let mut legacy_cover_offset_x: Option<u8> = None;
        if let Some(text) = read_config_text_with_recovery(path) {
            for raw_line in text.lines() {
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
                    "fps_cap" => cfg.fps_cap = val.parse().unwrap_or(30),
                    "speed_percent" => cfg.speed_percent = val.parse().unwrap_or(100).clamp(25, 200),
                    "dim_percent" => cfg.dim_percent = val.parse().unwrap_or(0).min(60),
                    "screensaver_idle_mins" => {
                        cfg.screensaver_idle_mins = val.parse().unwrap_or(0).min(120);
                    }
                    "import_resolution" => cfg.import_resolution = ImportResolution::from_str(val),
                    "battery_policy" => cfg.battery_policy = BatteryPolicy::from_str(val),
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
                    "library" => {
                        if !val.is_empty()
                            && !cfg.library.iter().any(|x| x.eq_ignore_ascii_case(val))
                        {
                            cfg.library.push(val.to_string());
                        }
                    }
                    _ => {}
                }
            }
        }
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

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to_path(&Self::config_path())
    }

    pub fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }

        let mut out = String::with_capacity(1536);
        out.push_str("# TinyFlow configuration (UTF-8 INI)\n");
        out.push_str(&format!("language={}\n", self.language.as_str()));
        out.push_str(&format!("ui_theme={}\n", self.ui_theme.as_str()));
        out.push_str(&format!("ui_layout={}\n", self.ui_layout.as_str()));
        out.push_str(&format!("video_path={}\n", self.video_path));
        out.push_str(&format!("scale_mode={}\n", self.scale_mode.as_str()));
        out.push_str(&format!("fps_cap={}\n", self.fps_cap));
        out.push_str(&format!("speed_percent={}\n", self.speed_percent));
        out.push_str(&format!("dim_percent={}\n", self.dim_percent));
        out.push_str(&format!(
            "screensaver_idle_mins={}\n",
            self.screensaver_idle_mins
        ));
        out.push_str(&format!(
            "import_resolution={}\n",
            self.import_resolution.as_str()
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

        for item in &self.library {
            out.push_str(&format!("library={}\n", item));
        }
        for (vpath, off) in &self.video_cover_offsets {
            if !vpath.is_empty() && *off != 50 {
                out.push_str(&format!("cover_offset={}|{}\n", vpath, (*off).min(100)));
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
            if self.library.len() > 64 {
                self.library.truncate(64);
            }
        }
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

    pub fn remove_from_library(&mut self, path: &str) {
        self.library.retain(|x| !x.eq_ignore_ascii_case(path));
        self.video_cover_offsets
            .retain(|(p, _)| !p.eq_ignore_ascii_case(path));
        for g in &mut self.groups {
            g.videos.retain(|x| !x.eq_ignore_ascii_case(path));
        }
    }

    pub fn prune_missing_library(&mut self) -> usize {
        let before = self.library.len();
        self.library.retain(|p| Path::new(p).exists());
        self.video_cover_offsets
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
    /// sibling variants (`source` + `_2k`) or falls back onto a heavy raw copy.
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
        crate::player::transcode::fold_library_families(&base, &self.video_path)
            .into_iter()
            .map(|f| f.active_path)
            .collect()
    }
}

/// Zero-dependency fair Shuffle-Bag + Sequential scheduler for wallpaper video groups.
/// Guarantees every video in the group plays once before reshuffling and never repeats
/// the exact same video twice in a row when the group contains 2+ videos.
pub struct PlaylistScheduler {
    rng_state: u64,
    played_in_cycle: Vec<String>,
}

impl PlaylistScheduler {
    pub fn new() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        let stack_addr = &nanos as *const u64 as u64;
        let seed = nanos ^ stack_addr.rotate_left(17) ^ 0xA076_1D64_78BD_642F;
        Self::with_seed(seed)
    }

    pub fn with_seed(seed: u64) -> Self {
        Self {
            rng_state: if seed == 0 { 0x9E37_79B9_7F4A_7C15 } else { seed },
            played_in_cycle: Vec::new(),
        }
    }

    pub fn reset(&mut self) {
        self.played_in_cycle.clear();
    }

    fn next_u64(&mut self) -> u64 {
        // xorshift64* (Marsaglia / Vigna) — fast, high statistical quality, zero dependencies.
        let mut x = self.rng_state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng_state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn pick_next(
        &mut self,
        pool: &[String],
        current: &str,
        order: PlaylistOrder,
    ) -> Option<String> {
        if pool.is_empty() {
            return None;
        }
        if pool.len() == 1 {
            return Some(pool[0].clone());
        }

        match order {
            PlaylistOrder::Sequential => {
                let pos = pool
                    .iter()
                    .position(|x| x.eq_ignore_ascii_case(current));
                match pos {
                    Some(i) => Some(pool[(i + 1) % pool.len()].clone()),
                    None => Some(pool[0].clone()),
                }
            }
            PlaylistOrder::Random => {
                // Keep only history entries still belonging to this pool.
                self.played_in_cycle
                    .retain(|h| pool.iter().any(|p| p.eq_ignore_ascii_case(h)));
                if !current.is_empty()
                    && pool.iter().any(|p| p.eq_ignore_ascii_case(current))
                    && !self
                        .played_in_cycle
                        .iter()
                        .any(|h| h.eq_ignore_ascii_case(current))
                {
                    self.played_in_cycle.push(current.to_string());
                }

                let mut candidates: Vec<&String> = pool
                    .iter()
                    .filter(|p| {
                        !p.eq_ignore_ascii_case(current)
                            && !self
                                .played_in_cycle
                                .iter()
                                .any(|h| h.eq_ignore_ascii_case(p))
                    })
                    .collect();

                if candidates.is_empty() {
                    // Full shuffle cycle finished — start a fresh bag while still avoiding immediate repeat.
                    self.played_in_cycle.clear();
                    if !current.is_empty() && pool.iter().any(|p| p.eq_ignore_ascii_case(current)) {
                        self.played_in_cycle.push(current.to_string());
                    }
                    candidates = pool
                        .iter()
                        .filter(|p| !p.eq_ignore_ascii_case(current))
                        .collect();
                }

                if candidates.is_empty() {
                    return Some(pool[0].clone());
                }
                let idx = (self.next_u64() as usize) % candidates.len();
                let picked = candidates[idx].clone();
                self.played_in_cycle.push(picked.clone());
                Some(picked)
            }
        }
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

fn config_backup_path(path: &Path) -> PathBuf {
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

/// Inspects a PE executable for an appended self-extracting TinyFlow MP4 trailer.
/// Returns `Some((pure_exe_len, mp4_payload_len))` if a valid `[MP4][u64 LE len][TFLWMP4\x01]`
/// overlay is present after the PE image and begins with an ISO BMFF `ftyp` header.
pub fn inspect_exe_trailer(exe_path: &Path) -> Option<(u64, u64)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = fs::File::open(exe_path).ok()?;
    let total_len = f.metadata().ok()?.len();
    if total_len < 64 + TRAILER_FOOTER_LEN + 16 {
        return None;
    }

    let mut mz = [0u8; 2];
    f.read_exact(&mut mz).ok()?;
    if &mz != b"MZ" {
        return None;
    }

    f.seek(SeekFrom::End(-(TRAILER_FOOTER_LEN as i64))).ok()?;
    let mut footer = [0u8; 16];
    f.read_exact(&mut footer).ok()?;
    if &footer[8..16] != TRAILER_MAGIC {
        return None;
    }

    let payload_len = u64::from_le_bytes([
        footer[0], footer[1], footer[2], footer[3], footer[4], footer[5], footer[6], footer[7],
    ]);
    if payload_len < 16 {
        return None;
    }

    let payload_offset = total_len
        .checked_sub(TRAILER_FOOTER_LEN)?
        .checked_sub(payload_len)?;
    if payload_offset < 64 {
        return None;
    }

    f.seek(SeekFrom::Start(payload_offset + 4)).ok()?;
    let mut ftyp = [0u8; 4];
    f.read_exact(&mut ftyp).ok()?;
    if &ftyp != b"ftyp" {
        return None;
    }

    Some((payload_offset, payload_len))
}

/// Streams `[offset .. offset + len]` from `src_path` into `dst_path` using a fixed 64 KB stack buffer
/// (zero multi-megabyte heap allocation, zero PE image working-set pollution).
fn stream_copy_n(src_path: &Path, offset: u64, len: u64, dst_path: &Path) -> std::io::Result<u64> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let mut src = fs::File::open(src_path)?;
    if offset > 0 {
        src.seek(SeekFrom::Start(offset))?;
    }
    let mut dst = fs::File::create(dst_path)?;
    let mut buf = [0u8; 64 * 1024];
    let mut remaining = len;
    while remaining > 0 {
        let to_read = (remaining as usize).min(buf.len());
        let n = src.read(&mut buf[..to_read])?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "truncated stream source",
            ));
        }
        dst.write_all(&buf[..n])?;
        remaining -= n as u64;
    }
    dst.flush()?;
    Ok(len)
}

/// Extracts the self-extracting MP4 trailer from `exe_path` into `dst_mp4` atomically,
/// skipping disk writes if `dst_mp4` already exists with the exact matching payload length.
pub fn extract_trailer_to_file(exe_path: &Path, dst_mp4: &Path) -> std::io::Result<u64> {
    let (offset, len) = inspect_exe_trailer(exe_path).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "no valid TinyFlow MP4 trailer")
    })?;

    if let Ok(meta) = fs::metadata(dst_mp4) {
        if meta.len() == len {
            return Ok(len);
        }
    }

    let parent = dst_mp4.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(
        ".tinyflow_trailer_extract_{}.tmp",
        std::process::id()
    ));
    stream_copy_n(exe_path, offset, len, &tmp)?;
    atomic_replace_file(&tmp, dst_mp4)?;
    Ok(len)
}

/// Copies `src_exe` to `dst_exe` while automatically stripping any appended MP4 trailer so the
/// installed resident `%LOCALAPPDATA%\TinyFlow\tinyflow.exe` stays a pure `< 800 KB` micro-engine.
pub fn copy_exe_stripped(src_exe: &Path, dst_exe: &Path) -> std::io::Result<u64> {
    let pure_len = match inspect_exe_trailer(src_exe) {
        Some((pure_exe_len, _)) => pure_exe_len,
        None => fs::metadata(src_exe)?.len(),
    };
    stream_copy_n(src_exe, 0, pure_len, dst_exe)
}

/// Appends `mp4_path` + 16-byte self-extracting trailer footer onto the pure PE portion of
/// `base_exe` (idempotent if `base_exe` already carries a trailer) and writes `out_exe` atomically.
pub fn pack_exe_with_trailer(
    base_exe: &Path,
    mp4_path: &Path,
    out_exe: &Path,
) -> std::io::Result<u64> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let pure_len = match inspect_exe_trailer(base_exe) {
        Some((pure_exe_len, _)) => pure_exe_len,
        None => fs::metadata(base_exe)?.len(),
    };

    let mut mp4 = fs::File::open(mp4_path)?;
    let mp4_len = mp4.metadata()?.len();
    if mp4_len < 16 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "MP4 asset too small",
        ));
    }
    let mut hdr = [0u8; 8];
    mp4.read_exact(&mut hdr)?;
    if &hdr[4..8] != b"ftyp" {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "asset is not a valid ISO BMFF MP4 (missing ftyp)",
        ));
    }
    mp4.seek(SeekFrom::Start(0))?;

    let parent = out_exe.parent().unwrap_or_else(|| Path::new("."));
    if !parent.as_os_str().is_empty() {
        fs::create_dir_all(parent)?;
    }
    let tmp = parent.join(format!(".tinyflow_pack_{}.tmp", std::process::id()));

    {
        let mut base = fs::File::open(base_exe)?;
        let mut out = fs::File::create(&tmp)?;
        let mut buf = [0u8; 64 * 1024];

        let mut rem = pure_len;
        while rem > 0 {
            let chunk = (rem as usize).min(buf.len());
            let n = base.read(&mut buf[..chunk])?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "truncated base executable",
                ));
            }
            out.write_all(&buf[..n])?;
            rem -= n as u64;
        }

        loop {
            let n = mp4.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
        }

        out.write_all(&mp4_len.to_le_bytes())?;
        out.write_all(TRAILER_MAGIC)?;
        out.flush()?;
    }

    let total = pure_len + mp4_len + TRAILER_FOOTER_LEN;
    atomic_replace_file(&tmp, out_exe)?;
    Ok(total)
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

const RUN_SUBKEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const STARTUP_APPROVED_RUN_SUBKEY: PCWSTR =
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
const RUN_VALUE: PCWSTR = w!("TinyFlow");
const AUTOSTART_TASK_NAME: &str = "TinyFlowAutostart";

fn current_windows_user_id() -> Option<String> {
    let user = std::env::var("USERNAME").ok()?;
    let user = user.trim();
    if user.is_empty() {
        return None;
    }
    if let Ok(domain) = std::env::var("USERDOMAIN") {
        let domain = domain.trim();
        if !domain.is_empty() {
            return Some(format!("{domain}\\{user}"));
        }
    }
    Some(user.to_string())
}

/// Checks whether the zero-UAC fast logon Task Scheduler entry (`\TinyFlowAutostart`) exists and is enabled.
pub fn has_fast_autostart_task() -> bool {
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let res = (|| -> windows::core::Result<bool> {
            let service: ITaskService =
                CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
            let empty = VARIANT::default();
            service.Connect(&empty, &empty, &empty, &empty)?;
            let root = service.GetFolder(&BSTR::from("\\"))?;
            let task = root.GetTask(&BSTR::from(AUTOSTART_TASK_NAME))?;
            let enabled = task.Enabled().unwrap_or(VARIANT_TRUE);
            Ok(enabled == VARIANT_TRUE)
        })();
        if com_ok {
            CoUninitialize();
        }
        res.unwrap_or(false)
    }
}

/// Registers or removes the zero-UAC user-level Task Scheduler logon task (`\TinyFlowAutostart`).
/// Unlike `HKCU\...\Run` (which Windows 11 throttles by 30-60s behind heavy startup apps),
/// a per-user `TASK_TRIGGER_LOGON` task launches TinyFlow within ~1-2 seconds of desktop logon
/// without requiring administrator/UAC privileges.
fn set_fast_autostart_task(exe: Option<&Path>) -> bool {
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let res = (|| -> windows::core::Result<bool> {
            let service: ITaskService =
                CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
            let empty = VARIANT::default();
            service.Connect(&empty, &empty, &empty, &empty)?;
            let root = service.GetFolder(&BSTR::from("\\"))?;

            let Some(exe_path) = exe else {
                // Ignore "task not found" errors when deleting.
                let _ = root.DeleteTask(&BSTR::from(AUTOSTART_TASK_NAME), 0);
                return Ok(true);
            };

            let Some(user_id) = current_windows_user_id() else {
                return Ok(false);
            };

            let td = service.NewTask(0)?;
            if let Ok(info) = td.RegistrationInfo() {
                let _ = info.SetDescription(&BSTR::from(
                    "Launch TinyFlow wallpaper engine immediately at user logon",
                ));
            }
            if let Ok(principal) = td.Principal() {
                let _ = principal.SetLogonType(TASK_LOGON_INTERACTIVE_TOKEN);
                let _ = principal.SetRunLevel(TASK_RUNLEVEL_LUA);
            }
            if let Ok(settings) = td.Settings() {
                // Critical for laptops: always start and stay alive on battery power with no 72h cap.
                let _ = settings.SetDisallowStartIfOnBatteries(VARIANT_FALSE);
                let _ = settings.SetStopIfGoingOnBatteries(VARIANT_FALSE);
                let _ = settings.SetExecutionTimeLimit(&BSTR::from("PT0S"));
                let _ = settings.SetStartWhenAvailable(VARIANT_TRUE);
                let _ = settings.SetMultipleInstances(TASK_INSTANCES_IGNORE_NEW);
            }

            let triggers = td.Triggers()?;
            let trigger = triggers.Create(TASK_TRIGGER_LOGON)?;
            let logon_trigger: ILogonTrigger = trigger.cast()?;
            logon_trigger.SetUserId(&BSTR::from(user_id.as_str()))?;

            let actions = td.Actions()?;
            let action = actions.Create(TASK_ACTION_EXEC)?;
            let exec_action: IExecAction = action.cast()?;
            exec_action.SetPath(&BSTR::from(exe_path.to_string_lossy().as_ref()))?;
            exec_action.SetArguments(&BSTR::from("--silent"))?;
            if let Some(dir) = exe_path.parent() {
                let _ = exec_action
                    .SetWorkingDirectory(&BSTR::from(dir.to_string_lossy().as_ref()));
            }

            let _ = root.RegisterTaskDefinition(
                &BSTR::from(AUTOSTART_TASK_NAME),
                &td,
                TASK_CREATE_OR_UPDATE.0,
                &empty,
                &empty,
                TASK_LOGON_INTERACTIVE_TOKEN,
                &empty,
            )?;
            Ok(true)
        })();
        if com_ok {
            CoUninitialize();
        }
        res.unwrap_or(false)
    }
}

fn is_startup_approved_byte_enabled(first_byte: u8) -> bool {
    // Windows StartupApproved convention: even first byte (e.g. 0x02) = enabled,
    // odd first byte (e.g. 0x03) = disabled via Task Manager.
    (first_byte & 1) == 0
}

fn is_run_key_approved_enabled() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            STARTUP_APPROVED_RUN_SUBKEY,
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return true;
        }
        let mut buf = [0u8; 16];
        let mut size = buf.len() as u32;
        let approved = if RegQueryValueExW(
            hkey,
            RUN_VALUE,
            None,
            None,
            Some(buf.as_mut_ptr()),
            Some(&mut size),
        )
        .is_ok()
            && size >= 1
        {
            is_startup_approved_byte_enabled(buf[0])
        } else {
            true
        };
        let _ = RegCloseKey(hkey);
        approved
    }
}

fn clear_startup_approved_disabled() {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            STARTUP_APPROVED_RUN_SUBKEY,
            0,
            KEY_SET_VALUE,
            &mut hkey,
        )
        .is_ok()
        {
            let _ = RegDeleteValueW(hkey, RUN_VALUE);
            let _ = RegCloseKey(hkey);
        }
    }
}

fn has_run_key_enabled() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, 0, KEY_READ, &mut hkey).is_err() {
            return false;
        }
        let mut size = 0u32;
        let exists = RegQueryValueExW(hkey, RUN_VALUE, None, None, None, Some(&mut size)).is_ok()
            && size > 0;
        let _ = RegCloseKey(hkey);
        exists && is_run_key_approved_enabled()
    }
}

pub fn is_autostart_enabled() -> bool {
    has_fast_autostart_task() || has_run_key_enabled()
}

pub fn set_autostart_for_exe(exe: &Path, enable: bool) -> bool {
    let task_ok = if enable {
        set_fast_autostart_task(Some(exe))
    } else {
        set_fast_autostart_task(None)
    };

    let run_ok = unsafe {
        let mut hkey = HKEY::default();
        let opened = if enable {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                RUN_SUBKEY,
                0,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut hkey,
                None,
            )
            .is_ok()
        } else {
            RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, 0, KEY_SET_VALUE, &mut hkey).is_ok()
        };
        if !opened {
            !enable
        } else {
            let ok = if enable {
                clear_startup_approved_disabled();
                let cmd = format!("\"{}\" --silent", exe.display());
                let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
                let bytes =
                    std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
                RegSetValueExW(hkey, RUN_VALUE, 0, REG_SZ, Some(bytes)).is_ok()
            } else {
                let _ = RegDeleteValueW(hkey, RUN_VALUE);
                true
            };
            let _ = RegCloseKey(hkey);
            ok
        }
    };

    if enable {
        task_ok || run_ok
    } else {
        task_ok && run_ok
    }
}

pub fn set_autostart_enabled(enable: bool) -> bool {
    if enable {
        if let Ok(exe) = std::env::current_exe() {
            set_autostart_for_exe(&exe, true)
        } else {
            false
        }
    } else {
        set_autostart_for_exe(Path::new(""), false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn named_video_groups_preserve_exact_check_order_and_cascade_removal() {
        let mut cfg = AppConfig::default();
        cfg.add_to_library("a.mp4");
        cfg.add_to_library("b.mp4");
        cfg.add_to_library("c.mp4");

        // No active group initially -> auto pool is empty (single-wallpaper mode)
        assert!(cfg.active_playlist_pool().is_empty());

        // Create Group 1 and check videos in custom order: c -> a -> b
        let g1 = cfg.create_group("分组");
        assert_eq!(g1, "分组 1");
        assert_eq!(cfg.toggle_video_in_active_group("c.mp4"), Some(1));
        assert_eq!(cfg.toggle_video_in_active_group("a.mp4"), Some(2));
        assert_eq!(cfg.toggle_video_in_active_group("b.mp4"), Some(3));
        assert_eq!(cfg.active_group_video_order("c.mp4"), Some(1));
        assert_eq!(cfg.active_group_video_order("a.mp4"), Some(2));
        assert_eq!(cfg.active_group_video_order("b.mp4"), Some(3));
        assert_eq!(
            cfg.active_playlist_pool(),
            vec!["c.mp4".to_string(), "a.mp4".to_string(), "b.mp4".to_string()]
        );

        // Unchecking #2 ("a.mp4") shifts #3 ("b.mp4") to #2 while keeping exact relative order!
        assert_eq!(cfg.toggle_video_in_active_group("a.mp4"), None);
        assert_eq!(cfg.active_group_video_order("c.mp4"), Some(1));
        assert_eq!(cfg.active_group_video_order("b.mp4"), Some(2));

        // Creating Group 2 gets unique name & independent selection
        let g2 = cfg.create_group("分组");
        assert_eq!(g2, "分组 2");
        assert_eq!(cfg.toggle_video_in_active_group("b.mp4"), Some(1));
        assert_eq!(cfg.active_playlist_pool(), vec!["b.mp4".to_string()]);

        // Removing from library cascades across ALL groups
        cfg.remove_from_library("b.mp4");
        assert!(cfg.active_playlist_pool().is_empty());
        cfg.active_group = g1;
        assert_eq!(cfg.active_playlist_pool(), vec!["c.mp4".to_string()]);

        // Deleting active group returns cleanly to single-wallpaper mode
        cfg.delete_group("分组 1");
        assert!(cfg.active_group.is_empty());
        assert_eq!(cfg.groups.len(), 1);
    }

    #[test]
    fn sequential_scheduler_loops_curated_group_and_enters_from_outside() {
        let pool = vec!["v1.mp4".into(), "v2.mp4".into(), "v3.mp4".into()];
        let mut sched = PlaylistScheduler::with_seed(42);
        // Outside current video enters group at index 0
        assert_eq!(
            sched.pick_next(&pool, "other.mp4", PlaylistOrder::Sequential),
            Some("v1.mp4".into())
        );
        assert_eq!(
            sched.pick_next(&pool, "v1.mp4", PlaylistOrder::Sequential),
            Some("v2.mp4".into())
        );
        assert_eq!(
            sched.pick_next(&pool, "v2.mp4", PlaylistOrder::Sequential),
            Some("v3.mp4".into())
        );
        assert_eq!(
            sched.pick_next(&pool, "v3.mp4", PlaylistOrder::Sequential),
            Some("v1.mp4".into())
        );
    }

    #[test]
    fn random_shuffle_bag_never_repeats_adjacent_and_covers_entire_group() {
        let pool = vec![
            "v1.mp4".into(),
            "v2.mp4".into(),
            "v3.mp4".into(),
            "v4.mp4".into(),
        ];
        let mut sched = PlaylistScheduler::with_seed(0xCAFE_BABE_1234_5678);
        let mut cur = "v1.mp4".to_string();

        // First 3 picks from v1 must cover {v2, v3, v4} with zero duplicates
        let mut seen = HashSet::new();
        seen.insert(cur.clone());
        for _ in 0..3 {
            let next = sched
                .pick_next(&pool, &cur, PlaylistOrder::Random)
                .expect("must pick next");
            assert_ne!(next, cur, "must not repeat immediately");
            assert!(seen.insert(next.clone()), "must cover all unplayed items before reshuffle");
            cur = next;
        }
        assert_eq!(seen.len(), 4);

        // Over 40 subsequent picks across multiple cycles, never repeat the exact same video consecutively
        for _ in 0..40 {
            let next = sched
                .pick_next(&pool, &cur, PlaylistOrder::Random)
                .expect("must pick next");
            assert_ne!(next, cur, "shuffle must never repeat adjacent item");
            cur = next;
        }
    }

    #[test]
    fn ui_layout_roundtrips_grid_and_list_cleanly() {
        assert_eq!(UiLayout::default(), UiLayout::Grid);
        assert_eq!(UiLayout::from_str(UiLayout::Grid.as_str()), UiLayout::Grid);
        assert_eq!(UiLayout::from_str(UiLayout::List.as_str()), UiLayout::List);
        assert_eq!(UiLayout::from_str("LIST"), UiLayout::List);
        assert_eq!(UiLayout::from_str("unknown"), UiLayout::Grid);
    }

    #[test]
    fn star_prompt_triggers_after_one_hour_and_respects_snooze_and_dismiss() {
        let mut cfg = AppConfig::default();
        assert!(!cfg.should_show_star_prompt(0));
        assert!(!cfg.should_show_star_prompt(3599));
        assert!(cfg.should_show_star_prompt(3600));
        assert!(cfg.should_show_star_prompt(5400));

        // Snoozing at 3700s waits another full hour (7300s) before prompting again.
        cfg.snooze_star_prompt(3700);
        assert_eq!(cfg.usage_seconds, 3700);
        assert_eq!(cfg.star_prompt_next_secs, 7300);
        assert!(!cfg.should_show_star_prompt(3700));
        assert!(!cfg.should_show_star_prompt(7299));
        assert!(cfg.should_show_star_prompt(7300));

        // Dismissing permanently suppresses future prompts regardless of usage.
        cfg.star_prompt_dismissed = true;
        assert!(!cfg.should_show_star_prompt(999_999));
    }

    #[test]
    fn default_2k_wallpaper_asset_and_pe_trailer_roundtrip_and_strip() {
        use std::io::Read;
        // 1. Verify repository 2K MP4 asset exists on disk without `include_bytes!` bloating `.rdata`.
        let asset = Path::new("assets").join("default_sunset_waves_2k.mp4");
        let mut f = fs::File::open(&asset).expect("assets/default_sunset_waves_2k.mp4 must exist");
        let meta = f.metadata().unwrap();
        assert!(meta.len() > 1_000_000);
        let mut hdr = [0u8; 8];
        f.read_exact(&mut hdr).unwrap();
        assert_eq!(&hdr[4..8], b"ftyp");

        // 2. Verify pack -> inspect -> extract -> strip roundtrips byte-for-byte cleanly.
        let tmp_dir = std::env::temp_dir().join(format!("tinyflow_trailer_test_{}", std::process::id()));
        let _ = fs::create_dir_all(&tmp_dir);
        let fake_exe = tmp_dir.join("pure.exe");
        let fake_mp4 = tmp_dir.join("sample.mp4");
        let packed_exe = tmp_dir.join("packed.exe");
        let extracted_mp4 = tmp_dir.join("extracted.mp4");
        let stripped_exe = tmp_dir.join("stripped.exe");

        let mut exe_bytes = vec![0x90u8; 512];
        exe_bytes[0] = b'M';
        exe_bytes[1] = b'Z';
        let mut mp4_bytes = vec![0u8, 0, 0, 24, b'f', b't', b'y', b'p', b'i', b's', b'o', b'm'];
        mp4_bytes.extend_from_slice(&[0xAB; 200]);

        fs::write(&fake_exe, &exe_bytes).unwrap();
        fs::write(&fake_mp4, &mp4_bytes).unwrap();

        assert!(inspect_exe_trailer(&fake_exe).is_none());
        let packed_len = pack_exe_with_trailer(&fake_exe, &fake_mp4, &packed_exe).unwrap();
        assert_eq!(
            packed_len,
            (exe_bytes.len() + mp4_bytes.len()) as u64 + TRAILER_FOOTER_LEN
        );
        assert_eq!(
            inspect_exe_trailer(&packed_exe),
            Some((exe_bytes.len() as u64, mp4_bytes.len() as u64))
        );

        // Idempotent re-pack must not double-append trailer!
        let repacked_len = pack_exe_with_trailer(&packed_exe, &fake_mp4, &packed_exe).unwrap();
        assert_eq!(repacked_len, packed_len);

        extract_trailer_to_file(&packed_exe, &extracted_mp4).unwrap();
        assert_eq!(fs::read(&extracted_mp4).unwrap(), mp4_bytes);

        let stripped_len = copy_exe_stripped(&packed_exe, &stripped_exe).unwrap();
        assert_eq!(stripped_len, exe_bytes.len() as u64);
        assert_eq!(fs::read(&stripped_exe).unwrap(), exe_bytes);
        assert!(inspect_exe_trailer(&stripped_exe).is_none());

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn per_video_cover_offsets_are_independent_and_cleaned_on_removal() {
        let mut cfg = AppConfig::default();
        let a = r"D:\wall\cyberpunk.mp4";
        let b = r"D:\wall\anime.mp4";
        cfg.add_to_library(a);
        cfg.add_to_library(b);

        // Default is 50 (center) for every wallpaper
        assert_eq!(cfg.cover_offset_for(a), 50);
        assert_eq!(cfg.cover_offset_for(b), 50);

        // Setting A to 85 and B to 15 keeps them completely independent (case-insensitive)
        cfg.set_cover_offset_for(a, 85);
        cfg.set_cover_offset_for(b, 15);
        assert_eq!(cfg.cover_offset_for(r"d:\wall\CYBERPUNK.mp4"), 85);
        assert_eq!(cfg.cover_offset_for(b), 15);

        // Active offset follows whichever wallpaper is currently selected
        cfg.video_path = a.to_string();
        assert_eq!(cfg.active_cover_offset_x(), 85);
        cfg.video_path = b.to_string();
        assert_eq!(cfg.active_cover_offset_x(), 15);

        // Resetting back to 50 removes the stored entry; removing from library cleans up too
        cfg.set_cover_offset_for(a, 50);
        assert_eq!(cfg.cover_offset_for(a), 50);
        assert_eq!(cfg.video_cover_offsets.len(), 1);
        cfg.remove_from_library(b);
        assert!(cfg.video_cover_offsets.is_empty());

        // Same-family variants inherit Cover offset seamlessly without stale duplicates
        let raw = r"D:\wall\robin.mp4";
        let copy2k = r"D:\wall\robin_2k.mp4";
        cfg.set_cover_offset_for(copy2k, 100);
        assert_eq!(cfg.cover_offset_for(raw), 100);
        assert_eq!(cfg.cover_offset_for(copy2k), 100);
        cfg.set_cover_offset_for(raw, 72);
        assert_eq!(cfg.cover_offset_for(copy2k), 72);
        assert_eq!(cfg.video_cover_offsets.len(), 1);
        cfg.set_cover_offset_for(copy2k, 50);
        assert!(cfg.video_cover_offsets.is_empty());
    }

    #[test]
    fn startup_approved_byte_and_current_user_id_are_valid() {
        assert!(is_startup_approved_byte_enabled(0x02));
        assert!(is_startup_approved_byte_enabled(0x00));
        assert!(!is_startup_approved_byte_enabled(0x03));
        assert!(!is_startup_approved_byte_enabled(0x01));

        let uid = current_windows_user_id().expect("Windows USERNAME should be present");
        assert!(!uid.trim().is_empty());
    }

    #[test]
    fn atomic_config_save_creates_backup_and_recovers_from_corrupt_primary() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "tinyflow_cfg_atomic_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();
        let cfg_path = tmp_dir.join("config.ini");
        let bak_path = config_backup_path(&cfg_path);

        let mut cfg = AppConfig::default();
        cfg.video_path = r"D:\wall\sunset.mp4".to_string();
        cfg.fps_cap = 60;
        cfg.dim_percent = 30;
        cfg.save_to_path(&cfg_path).unwrap();
        assert!(cfg_path.is_file());

        // Second save snapshots the previous valid config into `.bak`.
        cfg.fps_cap = 24;
        cfg.save_to_path(&cfg_path).unwrap();
        assert!(bak_path.is_file());

        // Corrupt primary with NUL bytes -> load must transparently recover from `.bak`.
        fs::write(&cfg_path, "\0\0\0\0").unwrap();
        let recovered = AppConfig::load_from_path(&cfg_path);
        assert_eq!(recovered.video_path, r"D:\wall\sunset.mp4");
        assert_eq!(recovered.fps_cap, 60);
        assert_eq!(recovered.dim_percent, 30);

        // Missing primary -> also recovers from `.bak`.
        fs::remove_file(&cfg_path).unwrap();
        let recovered2 = AppConfig::load_from_path(&cfg_path);
        assert_eq!(recovered2.video_path, r"D:\wall\sunset.mp4");

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
