use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, OnceLock, RwLock};
use std::thread;
use std::time::Instant;

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Security::{
    AddAccessAllowedAce, GetLengthSid, GetTokenInformation, InitializeAcl,
    InitializeSecurityDescriptor, SetSecurityDescriptorDacl, TokenUser, ACL, ACL_REVISION, PSID,
    PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_ALL_ACCESS, FILE_ATTRIBUTE_NORMAL,
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_NONE,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, OpenProcessToken,
};

const LEGACY_PIPE_NAME: PCWSTR = w!(r"\\.\pipe\TinyFlow_IPC_v1");
const MAX_IPC_PAYLOAD_BYTES: usize = 32 * 1024;
const FLIGHT_RECORDER_CAP: usize = 512;

/// Returns the current user's raw SID bytes via `OpenProcessToken` + `GetTokenInformation(TokenUser)`.
fn query_current_user_sid_bytes() -> Option<Vec<u8>> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
        if needed == 0 {
            let _ = CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut _),
            needed,
            &mut needed,
        )
        .is_ok();
        let _ = CloseHandle(token);
        if !ok {
            return None;
        }
        let tu = &*(buf.as_ptr() as *const TOKEN_USER);
        let sid = tu.User.Sid;
        if sid.0.is_null() {
            return None;
        }
        let len = GetLengthSid(sid) as usize;
        if len == 0 || len > 256 {
            return None;
        }
        Some(std::slice::from_raw_parts(sid.0 as *const u8, len).to_vec())
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Builds a session- and user-isolated Named Pipe path (`\\.\pipe\TinyFlow_IPC_v2_s<sid>_<hash>`)
/// so Fast User Switching never collides across sessions and other local users cannot squat our pipe.
pub fn session_pipe_name() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        let mut session_id = 0u32;
        unsafe {
            let _ = ProcessIdToSessionId(GetCurrentProcessId(), &mut session_id);
        }
        let sid_hash = query_current_user_sid_bytes()
            .map(|b| fnv1a_64(&b))
            .unwrap_or_else(|| {
                let u = std::env::var("USERNAME").unwrap_or_else(|_| "user".to_string());
                fnv1a_64(u.as_bytes())
            });
        format!(r"\\.\pipe\TinyFlow_IPC_v2_s{session_id}_{sid_hash:016x}")
    })
}

/// RAII owner of a current-user-only Windows DACL (`SECURITY_ATTRIBUTES`) for `CreateNamedPipeW`.
struct CurrentUserPipeSecurity {
    _sid_bytes: Vec<u8>,
    _acl_buf: Vec<u32>,
    _sd: Box<SECURITY_DESCRIPTOR>,
    sa: SECURITY_ATTRIBUTES,
}

impl CurrentUserPipeSecurity {
    fn new() -> Option<Self> {
        let sid_bytes = query_current_user_sid_bytes()?;
        // Allocate generous DWORD-aligned buffer for 1 ACCESS_ALLOWED_ACE + SID.
        let acl_bytes = 64 + sid_bytes.len();
        let acl_dwords = acl_bytes.div_ceil(4);
        let mut acl_buf = vec![0u32; acl_dwords];
        let mut sd = Box::new(SECURITY_DESCRIPTOR::default());
        unsafe {
            let acl_ptr = acl_buf.as_mut_ptr() as *mut ACL;
            InitializeAcl(acl_ptr, (acl_buf.len() * 4) as u32, ACL_REVISION).ok()?;
            let sid = PSID(sid_bytes.as_ptr() as *mut _);
            AddAccessAllowedAce(acl_ptr, ACL_REVISION, FILE_ALL_ACCESS.0, sid).ok()?;
            let sd_ptr = PSECURITY_DESCRIPTOR(sd.as_mut() as *mut SECURITY_DESCRIPTOR as *mut _);
            InitializeSecurityDescriptor(sd_ptr, 1).ok()?;
            SetSecurityDescriptorDacl(sd_ptr, true, Some(acl_ptr), false).ok()?;
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd_ptr.0,
                bInheritHandle: false.into(),
            };
            Some(Self {
                _sid_bytes: sid_bytes,
                _acl_buf: acl_buf,
                _sd: sd,
                sa,
            })
        }
    }
}

/// Compact, zero-polling 512-entry state transition flight recorder (~12 KB) + per-state dwell
/// duration counters so daemon behavior and Deep Sleep power savings are directly verifiable.
#[derive(Debug, Clone)]
pub struct FlightEvent {
    pub uptime_secs: u64,
    pub from: &'static str,
    pub to: &'static str,
    pub reason: &'static str,
    pub mem_mb: f32,
    pub vram_mb: f32,
}

pub struct FlightRecorder {
    started: Instant,
    last_transition: Instant,
    current_state: &'static str,
    events: VecDeque<FlightEvent>,
    pub active_secs: u64,
    pub paused_secs: u64,
    pub hibernated_secs: u64,
    pub deep_sleep_secs: u64,
    pub transitions_total: u64,
}

impl FlightRecorder {
    pub fn new(initial_state: &'static str) -> Self {
        let now = Instant::now();
        Self {
            started: now,
            last_transition: now,
            current_state: initial_state,
            events: VecDeque::with_capacity(64),
            active_secs: 0,
            paused_secs: 0,
            hibernated_secs: 0,
            deep_sleep_secs: 0,
            transitions_total: 0,
        }
    }

    fn accumulate_until(&mut self, now: Instant) {
        let dt = now.saturating_duration_since(self.last_transition).as_secs();
        if dt == 0 {
            return;
        }
        match self.current_state {
            "Active" | "Eco" => self.active_secs = self.active_secs.saturating_add(dt),
            "Paused" => self.paused_secs = self.paused_secs.saturating_add(dt),
            "Hibernated" => self.hibernated_secs = self.hibernated_secs.saturating_add(dt),
            "DeepSleep" => self.deep_sleep_secs = self.deep_sleep_secs.saturating_add(dt),
            _ => {}
        }
        self.last_transition = now;
    }

    /// Records a state transition (no-op if `to == current_state` unless `force` is true).
    pub fn record(
        &mut self,
        to: &'static str,
        reason: &'static str,
        mem_mb: f32,
        vram_mb: f32,
        force: bool,
    ) {
        if !force && to == self.current_state {
            return;
        }
        let now = Instant::now();
        self.accumulate_until(now);
        let from = self.current_state;
        self.current_state = to;
        self.transitions_total = self.transitions_total.saturating_add(1);
        if self.events.len() >= FLIGHT_RECORDER_CAP {
            self.events.pop_front();
        }
        self.events.push_back(FlightEvent {
            uptime_secs: now.saturating_duration_since(self.started).as_secs(),
            from,
            to,
            reason,
            mem_mb,
            vram_mb,
        });
    }

    /// Formats a compact privacy-safe diagnostic summary (recent 24 transitions + state dwell shares).
    pub fn format_report(&mut self) -> String {
        let now = Instant::now();
        self.accumulate_until(now);
        let total = (self.active_secs + self.paused_secs + self.hibernated_secs + self.deep_sleep_secs).max(1);
        let sleep_pct = ((self.deep_sleep_secs + self.hibernated_secs) as f64 * 100.0) / total as f64;
        let mut out = String::with_capacity(1024);
        out.push_str(&format!(
            "uptime_secs={}\ncurrent_state={}\ntransitions={}\nactive_secs={}\npaused_secs={}\nhibernated_secs={}\ndeep_sleep_secs={}\nsleep_share_pct={:.1}\n",
            now.saturating_duration_since(self.started).as_secs(),
            self.current_state,
            self.transitions_total,
            self.active_secs,
            self.paused_secs,
            self.hibernated_secs,
            self.deep_sleep_secs,
            sleep_pct,
        ));
        let start = self.events.len().saturating_sub(24);
        for ev in self.events.iter().skip(start) {
            out.push_str(&format!(
                "ev=+{}s {}->{} ({}) ram={:.1}M vram={:.1}M\n",
                ev.uptime_secs, ev.from, ev.to, ev.reason, ev.mem_mb, ev.vram_mb
            ));
        }
        out
    }
}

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
/// Keeps a single persistent session- and user-isolated pipe handle open across requests
/// (current-user-only DACL, `FILE_FLAG_FIRST_PIPE_INSTANCE`, `PIPE_REJECT_REMOTE_CLIENTS`)
/// and stays completely blocked in kernel `ConnectNamedPipe` until `--settings` connects.
pub fn spawn_ipc_server(
    tx: Sender<IpcCommand>,
    telemetry: Arc<RwLock<DaemonTelemetry>>,
    flight: Arc<RwLock<FlightRecorder>>,
    status_queried: Arc<AtomicBool>,
    telemetry_timer_active: Arc<AtomicBool>,
    notify_hwnd_raw: isize,
    ipc_msg_id: u32,
) {
    thread::Builder::new()
        .name("tinyflow-ipc".to_string())
        .stack_size(256 * 1024)
        .spawn(move || unsafe {
            let pipe_hstr = HSTRING::from(session_pipe_name());
            let pipe_sec = CurrentUserPipeSecurity::new();
            let sa_ptr = pipe_sec.as_ref().map(|s| &s.sa as *const SECURITY_ATTRIBUTES);
            let mut pipe = INVALID_HANDLE_VALUE;
            let mut create_failures = 0u32;
            loop {
                if pipe == INVALID_HANDLE_VALUE {
                    pipe = CreateNamedPipeW(
                        PCWSTR(pipe_hstr.as_ptr()),
                        PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                        PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                        1,
                        16384,
                        4096,
                        0,
                        sa_ptr,
                    );
                    if pipe == INVALID_HANDLE_VALUE {
                        create_failures = create_failures.saturating_add(1);
                        // Back off smoothly (never tight-spin if another instance owns the pipe).
                        let delay_ms = (500u64 * create_failures.min(10) as u64).min(5000);
                        thread::sleep(std::time::Duration::from_millis(delay_ms));
                        continue;
                    }
                    create_failures = 0;
                }

                let connected = ConnectNamedPipe(pipe, None).is_ok()
                    || windows::Win32::Foundation::GetLastError() == ERROR_PIPE_CONNECTED;

                if connected {
                    if let Some(raw_req) = read_pipe_line(pipe, 4096) {
                        let req = raw_req.trim();

                        let response = match req {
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
                            "DIAG" => flight
                                .write()
                                .map(|mut f| f.format_report())
                                .unwrap_or_default(),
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

unsafe fn read_pipe_line(pipe: HANDLE, max_bytes: usize) -> Option<String> {
    let mut out = Vec::with_capacity(256);
    let mut chunk = [0u8; 512];
    while out.len() < max_bytes {
        let mut read = 0u32;
        if ReadFile(pipe, Some(&mut chunk), Some(&mut read), None).is_err() || read == 0 {
            break;
        }
        let slice = &chunk[..read as usize];
        out.extend_from_slice(slice);
        if slice.contains(&b'\n') {
            break;
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(String::from_utf8_lossy(&out).into_owned())
    }
}

unsafe fn read_pipe_all(pipe: HANDLE, max_bytes: usize) -> String {
    let mut out = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    while out.len() < max_bytes {
        let mut read = 0u32;
        if ReadFile(pipe, Some(&mut chunk), Some(&mut read), None).is_err() || read == 0 {
            break;
        }
        let remain = max_bytes - out.len();
        let take = (read as usize).min(remain);
        out.extend_from_slice(&chunk[..take]);
        if (read as usize) < chunk.len() {
            break;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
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

/// Sends a single command to the running daemon (preferring the session/user-isolated v2 pipe
/// with a 1-version fallback to legacy `TinyFlow_IPC_v1` for seamless in-place upgrades).
pub fn send_command(cmd: &str) -> Option<String> {
    let v2 = HSTRING::from(session_pipe_name());
    if let Some(resp) = send_command_on_pipe(PCWSTR(v2.as_ptr()), cmd) {
        return Some(resp);
    }
    send_command_on_pipe(LEGACY_PIPE_NAME, cmd)
}

fn send_command_on_pipe(pipe_name: PCWSTR, cmd: &str) -> Option<String> {
    unsafe {
        let _ = WaitNamedPipeW(pipe_name, 120);
        let handle = CreateFileW(
            pipe_name,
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
        let resp = if write_ok {
            read_pipe_all(handle, MAX_IPC_PAYLOAD_BYTES)
        } else {
            String::new()
        };
        let _ = CloseHandle(handle);
        if write_ok { Some(resp) } else { None }
    }
}

pub fn query_telemetry() -> Option<DaemonTelemetry> {
    let raw = send_command("STATUS")?;
    Some(DaemonTelemetry::deserialize(&raw))
}

pub fn query_diagnostics() -> Option<String> {
    send_command("DIAG")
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

    #[test]
    fn session_pipe_and_user_dacl_are_isolated_and_valid() {
        let name = session_pipe_name();
        assert!(name.starts_with(r"\\.\pipe\TinyFlow_IPC_v2_s"));
        assert!(name.len() > 35);
        assert!(CurrentUserPipeSecurity::new().is_some());
    }

    #[test]
    fn flight_recorder_caps_ring_buffer_and_formats_report() {
        let mut rec = FlightRecorder::new("Active");
        for i in 0..(FLIGHT_RECORDER_CAP + 20) {
            let next = if i % 2 == 0 { "Paused" } else { "DeepSleep" };
            rec.record(next, "test", 42.0, 18.0, false);
        }
        assert_eq!(rec.events.len(), FLIGHT_RECORDER_CAP);
        assert_eq!(rec.transitions_total, (FLIGHT_RECORDER_CAP + 20) as u64);
        let report = rec.format_report();
        assert!(report.contains("transitions=532"));
        assert!(report.contains("sleep_share_pct="));
    }
}

