use std::fs;
use std::path::{Path, PathBuf};

use windows::core::{w, PCWSTR};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ,
};

use crate::i18n::LanguageSetting;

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
pub enum MultiMonitorMode {
    Clone,
    Independent,
}

impl MultiMonitorMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clone => "clone",
            Self::Independent => "independent",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "independent" => Self::Independent,
            _ => Self::Clone,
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
    Fps20,
    Fps24,
    Normal,
}

impl BatteryPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::Fps20 => "fps20",
            Self::Fps24 => "fps24",
            Self::Normal => "normal",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "pause" => Self::Pause,
            "fps24" => Self::Fps24,
            "normal" => Self::Normal,
            _ => Self::Fps20,
        }
    }
}

/// Sentinel values for `AppConfig::playlist_interval_mins`.
pub const PLAYLIST_ON_VIDEO_END: u32 = 1;
pub const PLAYLIST_ON_BOOT: u32 = 1440;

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

#[derive(Debug, Clone, PartialEq)]
pub struct AppConfig {
    /// UI & tray language (`Auto` detects system language on startup; user can switch manually anytime).
    pub language: LanguageSetting,
    /// Default video path used when `multi_monitor_mode` is Clone or a monitor has no override.
    pub video_path: String,
    /// Multi-monitor layout strategy: Clone or Independent per screen.
    pub multi_monitor_mode: MultiMonitorMode,
    /// Per-monitor overrides: (monitor_device_name, video_path).
    pub monitor_videos: Vec<(String, String)>,
    /// Saved local video wallpaper library paths.
    pub library: Vec<String>,
    /// Aspect ratio scaling mode.
    pub scale_mode: ScaleMode,
    /// Active FPS cap (0 = follow native video FPS, 24, 30, 60).
    pub fps_cap: u32,
    /// Playback speed multiplier (50 = 0.5x, 75 = 0.75x, 100 = 1.0x, 125 = 1.25x).
    pub speed_percent: u32,
    /// Zero-shader dim scrim opacity (0..=60 percent) to improve desktop icon text legibility.
    pub dim_percent: u8,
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
    /// Automatically switch between `light_video_path` and `dark_video_path` based on Win11 Light/Dark theme.
    pub theme_auto_switch: bool,
    pub light_video_path: String,
    pub dark_video_path: String,
    /// Automatic playlist rotation trigger (0 = off, 1 = on video end, 5/15/30/60 = mins, 1440 = on boot).
    pub playlist_interval_mins: u32,
    /// Playback order for the active wallpaper group (`Sequential` loop or fair `Random` shuffle).
    pub playlist_order: PlaylistOrder,
    /// User-curated wallpaper video group for sequential/random rotation (empty = fallback to full library).
    pub playlist_group: Vec<String>,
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
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            language: LanguageSetting::Auto,
            video_path: String::new(),
            multi_monitor_mode: MultiMonitorMode::Clone,
            monitor_videos: Vec::new(),
            library: Vec::new(),
            scale_mode: ScaleMode::Cover,
            fps_cap: 30,
            speed_percent: 100,
            dim_percent: 0,
            battery_policy: BatteryPolicy::Fps20,
            occlusion_mode: OcclusionMode::SmartPerMonitor,
            hibernate_delay_secs: 15,
            hibernate_on_fullscreen: true,
            pause_on_battery_saver: true,
            sync_static_wallpaper: true,
            original_static_wallpaper: String::new(),
            original_static_position: -1,
            hotkeys_enabled: true,
            theme_auto_switch: false,
            light_video_path: String::new(),
            dark_video_path: String::new(),
            playlist_interval_mins: 0,
            playlist_order: PlaylistOrder::Sequential,
            playlist_group: Vec::new(),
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
        let mut cfg = Self::default();
        let mut ignore_loaded = false;
        let path = Self::config_path();
        if let Ok(text) = fs::read_to_string(&path) {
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
                    "video_path" => cfg.video_path = val.to_string(),
                    "multi_monitor_mode" => cfg.multi_monitor_mode = MultiMonitorMode::from_str(val),
                    "same_on_all_monitors" => {
                        // Backwards-compatible migration from v0.1/v0.2 config.ini
                        cfg.multi_monitor_mode = if parse_bool(val, true) {
                            MultiMonitorMode::Clone
                        } else {
                            MultiMonitorMode::Independent
                        };
                    }
                    "scale_mode" => cfg.scale_mode = ScaleMode::from_str(val),
                    "fps_cap" => cfg.fps_cap = val.parse().unwrap_or(30),
                    "speed_percent" => cfg.speed_percent = val.parse().unwrap_or(100).clamp(25, 200),
                    "dim_percent" => cfg.dim_percent = val.parse().unwrap_or(0).min(60),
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
                    "theme_auto_switch" => cfg.theme_auto_switch = parse_bool(val, false),
                    "light_video_path" => cfg.light_video_path = val.to_string(),
                    "dark_video_path" => cfg.dark_video_path = val.to_string(),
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
                    "playlist_group" => {
                        if !val.is_empty()
                            && !cfg
                                .playlist_group
                                .iter()
                                .any(|x| x.eq_ignore_ascii_case(val))
                        {
                            cfg.playlist_group.push(val.to_string());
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
                    "library" => {
                        if !val.is_empty()
                            && !cfg.library.iter().any(|x| x.eq_ignore_ascii_case(val))
                        {
                            cfg.library.push(val.to_string());
                        }
                    }
                    _ if key.starts_with("monitor.") => {
                        let dev = &key["monitor.".len()..];
                        if !dev.is_empty() {
                            cfg.set_monitor_video(dev, val.to_string());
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
        }
        cfg
    }

    pub fn save(&self) -> std::io::Result<()> {
        let dir = Self::config_dir();
        fs::create_dir_all(&dir)?;

        let mut out = String::with_capacity(1536);
        out.push_str("# TinyFlow configuration (UTF-8 INI)\n");
        out.push_str(&format!("language={}\n", self.language.as_str()));
        out.push_str(&format!("video_path={}\n", self.video_path));
        out.push_str(&format!(
            "multi_monitor_mode={}\n",
            self.multi_monitor_mode.as_str()
        ));
        out.push_str(&format!("scale_mode={}\n", self.scale_mode.as_str()));
        out.push_str(&format!("fps_cap={}\n", self.fps_cap));
        out.push_str(&format!("speed_percent={}\n", self.speed_percent));
        out.push_str(&format!("dim_percent={}\n", self.dim_percent));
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
        out.push_str(&format!(
            "theme_auto_switch={}\n",
            bool_str(self.theme_auto_switch)
        ));
        out.push_str(&format!("light_video_path={}\n", self.light_video_path));
        out.push_str(&format!("dark_video_path={}\n", self.dark_video_path));
        if self.playlist_interval_mins == PLAYLIST_ON_VIDEO_END {
            out.push_str("playlist_interval_mins=eof\n");
        } else {
            out.push_str(&format!(
                "playlist_interval_mins={}\n",
                self.playlist_interval_mins
            ));
        }
        out.push_str(&format!("playlist_order={}\n", self.playlist_order.as_str()));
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

        for (dev, path) in &self.monitor_videos {
            out.push_str(&format!("monitor.{}={}\n", dev, path));
        }
        for item in &self.library {
            out.push_str(&format!("library={}\n", item));
        }
        for item in &self.playlist_group {
            out.push_str(&format!("playlist_group={}\n", item));
        }

        let path = Self::config_path();
        let tmp = dir.join("config.ini.tmp");
        fs::write(&tmp, out)?;
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub fn effective_global_video(&self, system_dark: bool) -> &str {
        if self.theme_auto_switch {
            let preferred = if system_dark {
                &self.dark_video_path
            } else {
                &self.light_video_path
            };
            if !preferred.is_empty() {
                return preferred;
            }
        }
        &self.video_path
    }

    pub fn video_for_monitor(&self, device_name: &str, system_dark: bool) -> &str {
        if self.multi_monitor_mode != MultiMonitorMode::Independent {
            return self.effective_global_video(system_dark);
        }
        if let Some((_, p)) = self
            .monitor_videos
            .iter()
            .find(|(d, _)| d.eq_ignore_ascii_case(device_name))
        {
            if !p.is_empty() {
                return p;
            }
        }
        self.effective_global_video(system_dark)
    }

    pub fn set_monitor_video(&mut self, device_name: &str, path: String) {
        if let Some(entry) = self
            .monitor_videos
            .iter_mut()
            .find(|(d, _)| d.eq_ignore_ascii_case(device_name))
        {
            entry.1 = path;
        } else {
            self.monitor_videos.push((device_name.to_string(), path));
        }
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

    pub fn remove_from_library(&mut self, path: &str) {
        self.library.retain(|x| !x.eq_ignore_ascii_case(path));
        self.playlist_group
            .retain(|x| !x.eq_ignore_ascii_case(path));
    }

    pub fn prune_missing_library(&mut self) -> usize {
        let before = self.library.len();
        self.library.retain(|p| Path::new(p).exists());
        self.playlist_group.retain(|p| Path::new(p).exists());
        before.saturating_sub(self.library.len())
    }

    pub fn is_in_playlist_group(&self, path: &str) -> bool {
        !path.is_empty()
            && self
                .playlist_group
                .iter()
                .any(|x| x.eq_ignore_ascii_case(path))
    }

    pub fn add_to_playlist_group(&mut self, path: &str) {
        if path.is_empty() {
            return;
        }
        self.add_to_library(path);
        if !self.is_in_playlist_group(path) {
            self.playlist_group.push(path.to_string());
        }
    }

    /// Toggles `path` inside the curated wallpaper video group. Returns `true` if now included.
    pub fn toggle_playlist_group(&mut self, path: &str) -> bool {
        if path.is_empty() {
            return false;
        }
        if self.is_in_playlist_group(path) {
            self.playlist_group
                .retain(|x| !x.eq_ignore_ascii_case(path));
            false
        } else {
            self.add_to_library(path);
            self.playlist_group.push(path.to_string());
            true
        }
    }

    pub fn select_all_to_playlist_group(&mut self) {
        for p in self.library.clone() {
            if Path::new(&p).exists() && !self.is_in_playlist_group(&p) {
                self.playlist_group.push(p);
            }
        }
    }

    pub fn clear_playlist_group(&mut self) {
        self.playlist_group.clear();
    }

    /// Returns the active playlist pool: user's curated `playlist_group` if non-empty,
    /// otherwise falls back to the full `library`. Missing files on disk are skipped when
    /// at least one existing file is available.
    pub fn active_playlist_pool(&self) -> Vec<String> {
        let source = if !self.playlist_group.is_empty() {
            &self.playlist_group
        } else {
            &self.library
        };
        let existing: Vec<String> = source
            .iter()
            .filter(|p| Path::new(p).exists())
            .cloned()
            .collect();
        if !existing.is_empty() {
            existing
        } else {
            source.clone()
        }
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
const RUN_VALUE: PCWSTR = w!("TinyFlow");

pub fn is_autostart_enabled() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, 0, KEY_READ, &mut hkey).is_err() {
            return false;
        }
        let mut size = 0u32;
        let exists = RegQueryValueExW(hkey, RUN_VALUE, None, None, None, Some(&mut size)).is_ok()
            && size > 0;
        let _ = RegCloseKey(hkey);
        exists
    }
}

pub fn set_autostart_enabled(enable: bool) -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, 0, KEY_SET_VALUE, &mut hkey).is_err() {
            return false;
        }
        let ok = if enable {
            if let Ok(exe) = std::env::current_exe() {
                let cmd = format!("\"{}\" --silent", exe.display());
                let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
                let bytes =
                    std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
                RegSetValueExW(hkey, RUN_VALUE, 0, REG_SZ, Some(bytes)).is_ok()
            } else {
                false
            }
        } else {
            let _ = RegDeleteValueW(hkey, RUN_VALUE);
            true
        };
        let _ = RegCloseKey(hkey);
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn playlist_group_overrides_library_and_cascades_removal() {
        let mut cfg = AppConfig::default();
        cfg.add_to_library("a.mp4");
        cfg.add_to_library("b.mp4");
        cfg.add_to_library("c.mp4");

        // Empty custom group falls back to full library
        assert_eq!(cfg.active_playlist_pool().len(), 3);

        // Curated group restricts active rotation strictly to selected videos
        assert!(cfg.toggle_playlist_group("a.mp4"));
        assert!(cfg.toggle_playlist_group("c.mp4"));
        assert_eq!(
            cfg.active_playlist_pool(),
            vec!["a.mp4".to_string(), "c.mp4".to_string()]
        );

        // Removing a video from library removes it from playlist_group too
        cfg.remove_from_library("a.mp4");
        assert!(!cfg.is_in_playlist_group("a.mp4"));
        assert_eq!(cfg.active_playlist_pool(), vec!["c.mp4".to_string()]);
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
}
