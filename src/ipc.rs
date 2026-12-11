use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, RwLock};
use std::thread;

use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ,
    FILE_GENERIC_WRITE, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW, PIPE_READMODE_BYTE,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};

const PIPE_NAME: windows::core::PCWSTR = w!(r"\\.\pipe\TinyFlow_IPC_v1");

#[derive(Debug, Clone)]
pub enum IpcCommand {
    ReloadConfig,
    OpenSettings,
    TogglePause,
    NextWallpaper,
    PreviewScreensaver,
    ReattachDesktop,
    TrimVram,
    Quit,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct MonitorStatusSnapshot {
    pub device_name: String,
    pub width: i32,
    pub height: i32,
    pub state: String,
    pub render_path: String,
    pub hw_decode: bool,
    pub fps: f32,
    pub video_w: u32,
    pub video_h: u32,
    pub video_path: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DaemonTelemetry {
    pub topology: String,
    pub adapter_name: String,
    pub is_low_power_gpu: bool,
    pub on_battery: bool,
    pub battery_saver: bool,
    pub eco_qos_active: bool,
    pub manual_paused: bool,
    pub working_set_mb: f32,
    pub vram_mb: f32,
    pub usage_seconds: u64,
    pub primary: Option<MonitorStatusSnapshot>,
}

impl DaemonTelemetry {
    /// Compact line-based serialization (zero serde/json dependency).
    pub fn serialize(&self) -> String {
        let mut s = String::with_capacity(384);
        s.push_str(&format!("topology={}\n", sanitize(&self.topology)));
        s.push_str(&format!("adapter={}\n", sanitize(&self.adapter_name)));
        s.push_str(&format!("low_power_gpu={}\n", self.is_low_power_gpu as u8));
        s.push_str(&format!("on_battery={}\n", self.on_battery as u8));
        s.push_str(&format!("battery_saver={}\n", self.battery_saver as u8));
        s.push_str(&format!("eco_qos={}\n", self.eco_qos_active as u8));
        s.push_str(&format!("manual_paused={}\n", self.manual_paused as u8));
        s.push_str(&format!("mem_mb={:.1}\n", self.working_set_mb));
        s.push_str(&format!("vram_mb={:.1}\n", self.vram_mb));
        s.push_str(&format!("usage_secs={}\n", self.usage_seconds));
        if let Some(ref m) = self.primary {
            s.push_str(&format!(
                "mon={}|{}|{}|{}|{}|{}|{:.1}|{}|{}|{}\n",
                sanitize(&m.device_name),
                m.width,
                m.height,
                sanitize(&m.state),
                sanitize(&m.render_path),
                m.hw_decode as u8,
                m.fps,
                m.video_w,
                m.video_h,
                sanitize(&m.video_path),
            ));
        }
        s
    }

    pub fn deserialize(text: &str) -> Self {
        let mut t = Self::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            match k {
                "topology" => t.topology = v.to_string(),
                "adapter" => t.adapter_name = v.to_string(),
                "low_power_gpu" => t.is_low_power_gpu = v == "1",
                "on_battery" => t.on_battery = v == "1",
                "battery_saver" => t.battery_saver = v == "1",
                "eco_qos" => t.eco_qos_active = v == "1",
                "manual_paused" => t.manual_paused = v == "1",
                "mem_mb" => t.working_set_mb = v.parse().unwrap_or(0.0),
                "vram_mb" => t.vram_mb = v.parse().unwrap_or(0.0),
                "usage_secs" => t.usage_seconds = v.parse().unwrap_or(0),
                "mon" => {
                    let parts: Vec<&str> = v.splitn(10, '|').collect();
                    if parts.len() == 10 {
                        t.primary = Some(MonitorStatusSnapshot {
                            device_name: parts[0].to_string(),
                            width: parts[1].parse().unwrap_or(0),
                            height: parts[2].parse().unwrap_or(0),
                            state: parts[3].to_string(),
                            render_path: parts[4].to_string(),
                            hw_decode: parts[5] == "1",
                            fps: parts[6].parse().unwrap_or(0.0),
                            video_w: parts[7].parse().unwrap_or(0),
                            video_h: parts[8].parse().unwrap_or(0),
                            video_path: parts[9].to_string(),
                        });
                    }
                }
                _ => {}
            }
        }
        t
    }
}

fn sanitize(s: &str) -> String {
    s.replace(['\r', '\n', '|'], " ")
}

/// Spawns a lightweight Named Pipe server thread on the daemon process.
/// Keeps a single persistent pipe handle open across requests (no teardown/recreate race window)
/// and stays completely blocked in kernel `ConnectNamedPipe` until `--settings` connects.
pub fn spawn_ipc_server(
    tx: Sender<IpcCommand>,
    telemetry: Arc<RwLock<DaemonTelemetry>>,
    status_queried: Arc<AtomicBool>,
    telemetry_timer_active: Arc<AtomicBool>,
    notify_hwnd_raw: isize,
    ipc_msg_id: u32,
) {
    thread::Builder::new()
        .name("tinyflow-ipc".to_string())
        .stack_size(256 * 1024)
        .spawn(move || unsafe {
            let mut pipe = INVALID_HANDLE_VALUE;
            loop {
                if pipe == INVALID_HANDLE_VALUE {
                    pipe = CreateNamedPipeW(
                        PIPE_NAME,
                        PIPE_ACCESS_DUPLEX,
                        PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                        4,
                        8192,
                        4096,
                        0,
                        None,
                    );
                    if pipe == INVALID_HANDLE_VALUE {
                        thread::sleep(std::time::Duration::from_millis(500));
                        continue;
                    }
                }

                let connected = ConnectNamedPipe(pipe, None).is_ok()
                    || windows::Win32::Foundation::GetLastError() == ERROR_PIPE_CONNECTED;

                if connected {
                    let mut buf = [0u8; 1024];
                    let mut read = 0u32;
                    if ReadFile(pipe, Some(&mut buf), Some(&mut read), None).is_ok() && read > 0 {
                        let req = String::from_utf8_lossy(&buf[..read as usize])
                            .trim()
                            .to_string();

                        let response = match req.as_str() {
                            "STATUS" => {
                                status_queried.store(true, Ordering::Relaxed);
                                if !telemetry_timer_active.load(Ordering::Relaxed) {
                                    wake_daemon(notify_hwnd_raw, ipc_msg_id);
                                }
                                telemetry
                                    .read()
                                    .map(|t| t.serialize())
                                    .unwrap_or_default()
                            }
                            "RELOAD" => {
                                let _ = tx.send(IpcCommand::ReloadConfig);
                                wake_daemon(notify_hwnd_raw, ipc_msg_id);
                                "OK\n".to_string()
                            }
                            "OPEN_SETTINGS" => {
                                let _ = tx.send(IpcCommand::OpenSettings);
                                wake_daemon(notify_hwnd_raw, ipc_msg_id);
                                "OK\n".to_string()
                            }
                            "TOGGLE_PAUSE" => {
                                let _ = tx.send(IpcCommand::TogglePause);
                                wake_daemon(notify_hwnd_raw, ipc_msg_id);
                                "OK\n".to_string()
                            }
                            "NEXT" => {
                                let _ = tx.send(IpcCommand::NextWallpaper);
                                wake_daemon(notify_hwnd_raw, ipc_msg_id);
                                "OK\n".to_string()
                            }
                            "PREVIEW_SCREENSAVER" => {
                                let _ = tx.send(IpcCommand::PreviewScreensaver);
                                wake_daemon(notify_hwnd_raw, ipc_msg_id);
                                "OK\n".to_string()
                            }
                            "REATTACH" => {
                                let _ = tx.send(IpcCommand::ReattachDesktop);
                                wake_daemon(notify_hwnd_raw, ipc_msg_id);
                                "OK\n".to_string()
                            }
                            "TRIM" => {
                                let _ = tx.send(IpcCommand::TrimVram);
                                wake_daemon(notify_hwnd_raw, ipc_msg_id);
                                "OK\n".to_string()
                            }
                            "QUIT" => {
                                let _ = tx.send(IpcCommand::Quit);
                                wake_daemon(notify_hwnd_raw, ipc_msg_id);
                                "OK\n".to_string()
                            }
                            _ => "ERR\n".to_string(),
                        };

                        let mut written = 0u32;
                        if WriteFile(pipe, Some(response.as_bytes()), Some(&mut written), None)
                            .is_ok()
                        {
                            let _ = FlushFileBuffers(pipe);
                        }
                    }
                    if DisconnectNamedPipe(pipe).is_err() {
                        let _ = CloseHandle(pipe);
                        pipe = INVALID_HANDLE_VALUE;
                    }
                } else {
                    let _ = CloseHandle(pipe);
                    pipe = INVALID_HANDLE_VALUE;
                }
            }
        })
        .ok();
}

fn wake_daemon(hwnd_raw: isize, msg_id: u32) {
    if hwnd_raw != 0 {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                windows::Win32::Foundation::HWND(hwnd_raw as *mut _),
                msg_id,
                windows::Win32::Foundation::WPARAM(0),
                windows::Win32::Foundation::LPARAM(0),
            );
        }
    }
}

/// Sends a single command to the running daemon and returns its response.
pub fn send_command(cmd: &str) -> Option<String> {
    unsafe {
        let _ = WaitNamedPipeW(PIPE_NAME, 120);
        let handle = CreateFileW(
            PIPE_NAME,
            (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
        .ok()?;

        let mut written = 0u32;
        let payload = format!("{}\n", cmd);
        let write_ok = WriteFile(handle, Some(payload.as_bytes()), Some(&mut written), None).is_ok();
        let mut resp = String::new();
        if write_ok {
            let mut buf = [0u8; 8192];
            let mut read = 0u32;
            if ReadFile(handle, Some(&mut buf), Some(&mut read), None).is_ok() && read > 0 {
                resp = String::from_utf8_lossy(&buf[..read as usize]).to_string();
            }
        }
        let _ = CloseHandle(handle);
        if write_ok { Some(resp) } else { None }
    }
}

pub fn query_telemetry() -> Option<DaemonTelemetry> {
    let raw = send_command("STATUS")?;
    Some(DaemonTelemetry::deserialize(&raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telemetry_roundtrip() {
        let orig = DaemonTelemetry {
            topology: "Win11 24H2+ RaisedDesktop".to_string(),
            adapter_name: "Intel(R) Arc(TM) B370 GPU".to_string(),
            is_low_power_gpu: true,
            on_battery: false,
            battery_saver: false,
            eco_qos_active: true,
            manual_paused: false,
            working_set_mb: 24.5,
            vram_mb: 18.2,
            usage_seconds: 3725,
            primary: Some(MonitorStatusSnapshot {
                device_name: r"\\.\DISPLAY1".to_string(),
                width: 2560,
                height: 1600,
                state: "Active".to_string(),
                render_path: "MPO DecodeSwapChain (Zero-Copy)".to_string(),
                hw_decode: true,
                fps: 30.0,
                video_w: 1920,
                video_h: 1080,
                video_path: r"D:\Videos\rain.mp4".to_string(),
            }),
        };

        let wire = orig.serialize();
        let parsed = DaemonTelemetry::deserialize(&wire);
        assert_eq!(parsed.topology, orig.topology);
        assert_eq!(parsed.adapter_name, orig.adapter_name);
        assert!(parsed.is_low_power_gpu);
        assert!((parsed.vram_mb - 18.2).abs() < 0.05);
        assert_eq!(parsed.usage_seconds, 3725);
        let mon = parsed.primary.expect("primary monitor telemetry");
        assert_eq!(mon.width, 2560);
        assert!(mon.hw_decode);
        assert_eq!(mon.video_path, r"D:\Videos\rain.mp4");
    }
}

