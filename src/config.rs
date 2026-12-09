use std::fs;
use std::path::{Path, PathBuf};

use windows::core::{w, PCWSTR};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ,
};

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppConfig {
    /// Default video path used when `same_on_all_monitors` is true or a monitor has no override.
    pub video_path: String,
    /// When true, all monitors play `video_path`. When false, each monitor can have its own video.
    pub same_on_all_monitors: bool,
    /// Per-monitor overrides: (monitor_device_name, video_path).
    pub monitor_videos: Vec<(String, String)>,
    /// Saved local video wallpaper library paths.
    pub library: Vec<String>,
    /// Aspect ratio scaling mode.
    pub scale_mode: ScaleMode,
    /// Active FPS cap (0 = follow native video FPS, 24, 30, 60).
    pub fps_cap: u32,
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
            video_path: String::new(),
            same_on_all_monitors: true,
            monitor_videos: Vec::new(),
            library: Vec::new(),
            scale_mode: ScaleMode::Cover,
            fps_cap: 30,
            battery_policy: BatteryPolicy::Fps20,
            occlusion_mode: OcclusionMode::SmartPerMonitor,
            hibernate_delay_secs: 15,
            hibernate_on_fullscreen: true,
            pause_on_battery_saver: true,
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
                    "video_path" => cfg.video_path = val.to_string(),
                    "same_on_all_monitors" => cfg.same_on_all_monitors = parse_bool(val, true),
                    "scale_mode" => cfg.scale_mode = ScaleMode::from_str(val),
                    "fps_cap" => cfg.fps_cap = val.parse().unwrap_or(30),
                    "battery_policy" => cfg.battery_policy = BatteryPolicy::from_str(val),
                    "occlusion_mode" => cfg.occlusion_mode = OcclusionMode::from_str(val),
                    "hibernate_delay_secs" => cfg.hibernate_delay_secs = val.parse().unwrap_or(15),
                    "hibernate_on_fullscreen" => {
                        cfg.hibernate_on_fullscreen = parse_bool(val, true)
                    }
                    "pause_on_battery_saver" => {
                        cfg.pause_on_battery_saver = parse_bool(val, true)
                    }
                    "prefer_igpu" => cfg.prefer_igpu = parse_bool(val, true),
                    "eco_qos" => cfg.eco_qos = parse_bool(val, true),
                    "autostart" => cfg.autostart = parse_bool(val, false),
                    "manual_paused" => cfg.manual_paused = parse_bool(val, false),
                    "dismiss_install_banner" => {
                        cfg.dismiss_install_banner = parse_bool(val, false)
                    }
                    "library" => {
                        if !val.is_empty() && !cfg.library.iter().any(|x| x.eq_ignore_ascii_case(val)) {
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
        // Sync autostart flag with actual registry value
        cfg.autostart = is_autostart_enabled();
        if !cfg.video_path.is_empty() {
            cfg.add_to_library(&cfg.video_path.clone());
        }
        cfg
    }

    pub fn save(&self) -> std::io::Result<()> {
        let dir = Self::config_dir();
        fs::create_dir_all(&dir)?;

        let mut out = String::with_capacity(1024);
        out.push_str("# TinyFlow configuration\n");
        out.push_str(&format!("video_path={}\n", self.video_path));
        out.push_str(&format!(
            "same_on_all_monitors={}\n",
            bool_str(self.same_on_all_monitors)
        ));
        out.push_str(&format!("scale_mode={}\n", self.scale_mode.as_str()));
        out.push_str(&format!("fps_cap={}\n", self.fps_cap));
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

        let path = Self::config_path();
        let tmp = dir.join("config.ini.tmp");
        fs::write(&tmp, out)?;
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub fn video_for_monitor(&self, device_name: &str) -> &str {
        if self.same_on_all_monitors {
            return &self.video_path;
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
        &self.video_path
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
                let cmd = format!("\"{}\"", exe.display());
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
