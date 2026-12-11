use std::cell::RefCell;
use std::io::{BufRead, BufReader};
use std::os::windows::io::AsRawHandle;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_PIPE_CONNECTED, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, LRESULT,
    WPARAM,
};
use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MFSTARTUP_LITE, MF_VERSION};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ,
    FILE_GENERIC_WRITE, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_INBOUND, PIPE_ACCESS_OUTBOUND,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW, PIPE_READMODE_BYTE,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{
    OpenProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, KillTimer,
    PostMessageW, PostQuitMessage, RegisterClassExW, SetTimer, TranslateMessage, MSG, WM_APP,
    WM_DESTROY, WM_TIMER, WNDCLASSEXW, WS_OVERLAPPED,
};

use crate::config::ScaleMode;
use crate::desktop::host::{probe_desktop_anchor, DesktopTopology, HostHealth, WallpaperHostWindow};
use crate::desktop::screensaver::ScreensaverWindow;
use crate::desktop::{primary_monitor, MonitorDescriptor};
use crate::ipc::MonitorStatusSnapshot;
use crate::player::gpu::GpuContext;
use crate::player::worker::MonitorPlayer;
use crate::player::{current_working_set_mb, set_eco_qos, set_low_memory_priority, PlaybackState};

const RENDERER_CTRL_CLASS: PCWSTR = w!("TinyFlowRendererCtrlWindow");
const WM_RENDERER_CMD: u32 = WM_APP + 60;
const WM_RENDERER_GPU_LOST: u32 = WM_APP + 61;
const WM_RENDERER_VIDEO_EOF: u32 = WM_APP + 62;
const WM_RENDERER_SS_DISMISS: u32 = WM_APP + 63;
const TIMER_RENDERER_TELEMETRY: usize = 1;
const TIMER_SS_FADE_DONE: usize = 2;

static PIPE_GEN: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RendererApplyParams {
    pub video_path: String,
    pub scale_mode: ScaleMode,
    pub cover_offset_x: u8,
    pub dim_percent: u8,
    pub fps_cap: u32,
    pub speed_percent: u32,
    pub notify_eof: bool,
    pub prefer_igpu: bool,
    pub eco_qos: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RendererCmd {
    Apply(RendererApplyParams),
    State {
        desired: PlaybackState,
        fps_cap: u32,
    },
    SyncGeometry,
    VerifyHeal,
    RebuildHost,
    TrimVram,
    ScreensaverEnter,
    ScreensaverExit,
    Shutdown,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RendererEvent {
    Ready {
        adapter_name: String,
        is_low_power_gpu: bool,
        topology_label: String,
        host_hwnd_raw: isize,
        ss_hwnd_raw: isize,
    },
    HostInfo {
        topology_label: String,
        host_hwnd_raw: isize,
        ss_hwnd_raw: isize,
    },
    Telemetry {
        mon: MonitorStatusSnapshot,
        ram_mb: f32,
        vram_mb: f32,
        screensaver_active: bool,
    },
    VideoEof,
    GpuLost,
    ScreensaverExited,
    ProcessExited {
        expected: bool,
    },
}

fn clean_field(s: &str) -> String {
    s.replace(['\r', '\n', '|'], " ")
}

fn state_to_str(s: PlaybackState) -> &'static str {
    match s {
        PlaybackState::Active => "Active",
        PlaybackState::EcoThrottled => "EcoThrottled",
        PlaybackState::Paused => "Paused",
        PlaybackState::Hibernated => "Hibernated",
        PlaybackState::NoVideo => "NoVideo",
    }
}

fn state_from_str(s: &str) -> PlaybackState {
    match s {
        "Active" => PlaybackState::Active,
        "EcoThrottled" => PlaybackState::EcoThrottled,
        "Paused" => PlaybackState::Paused,
        "Hibernated" => PlaybackState::Hibernated,
        _ => PlaybackState::NoVideo,
    }
}

impl RendererCmd {
    pub fn serialize(&self) -> String {
        match self {
            Self::Apply(p) => format!(
                "APPLY|{}|{}|{}|{}|{}|{}|{}|{}|{}\n",
                p.scale_mode.as_str(),
                p.cover_offset_x,
                p.dim_percent,
                p.fps_cap,
                p.speed_percent,
                p.notify_eof as u8,
                p.prefer_igpu as u8,
                p.eco_qos as u8,
                clean_field(&p.video_path),
            ),
            Self::State { desired, fps_cap } => {
                format!("STATE|{}|{}\n", state_to_str(*desired), fps_cap)
            }
            Self::SyncGeometry => "SYNC_GEOMETRY\n".to_string(),
            Self::VerifyHeal => "VERIFY_HEAL\n".to_string(),
            Self::RebuildHost => "REBUILD_HOST\n".to_string(),
            Self::TrimVram => "TRIM_VRAM\n".to_string(),
            Self::ScreensaverEnter => "SCREENSAVER_ENTER\n".to_string(),
            Self::ScreensaverExit => "SCREENSAVER_EXIT\n".to_string(),
            Self::Shutdown => "SHUTDOWN\n".to_string(),
        }
    }

    pub fn deserialize(line: &str) -> Option<Self> {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            return None;
        }
        let mut head = trimmed.splitn(2, '|');
        let tag = head.next()?;
        let rest = head.next().unwrap_or("");
        match tag {
            "APPLY" => {
                let parts: Vec<&str> = rest.splitn(9, '|').collect();
                if parts.len() != 9 {
                    return None;
                }
                Some(Self::Apply(RendererApplyParams {
                    scale_mode: ScaleMode::from_str(parts[0]),
                    cover_offset_x: parts[1].parse().unwrap_or(50),
                    dim_percent: parts[2].parse().unwrap_or(0),
                    fps_cap: parts[3].parse().unwrap_or(30),
                    speed_percent: parts[4].parse().unwrap_or(100),
                    notify_eof: parts[5] == "1",
                    prefer_igpu: parts[6] == "1",
                    eco_qos: parts[7] == "1",
                    video_path: parts[8].to_string(),
                }))
            }
            "STATE" => {
                let parts: Vec<&str> = rest.splitn(2, '|').collect();
                if parts.len() != 2 {
                    return None;
                }
                Some(Self::State {
                    desired: state_from_str(parts[0]),
                    fps_cap: parts[1].parse().unwrap_or(30),
                })
            }
            "SYNC_GEOMETRY" => Some(Self::SyncGeometry),
            "VERIFY_HEAL" => Some(Self::VerifyHeal),
            "REBUILD_HOST" => Some(Self::RebuildHost),
            "TRIM_VRAM" => Some(Self::TrimVram),
            "SCREENSAVER_ENTER" => Some(Self::ScreensaverEnter),
            "SCREENSAVER_EXIT" => Some(Self::ScreensaverExit),
            "SHUTDOWN" => Some(Self::Shutdown),
            _ => None,
        }
    }
}

impl RendererEvent {
    pub fn serialize(&self) -> String {
        match self {
            Self::Ready {
                adapter_name,
                is_low_power_gpu,
                topology_label,
                host_hwnd_raw,
                ss_hwnd_raw,
            } => format!(
                "READY|{}|{}|{}|{}|{}\n",
                *is_low_power_gpu as u8,
                host_hwnd_raw,
                ss_hwnd_raw,
                clean_field(topology_label),
                clean_field(adapter_name),
            ),
            Self::HostInfo {
                topology_label,
                host_hwnd_raw,
                ss_hwnd_raw,
            } => format!(
                "HOST|{}|{}|{}\n",
                host_hwnd_raw,
                ss_hwnd_raw,
                clean_field(topology_label),
            ),
            Self::Telemetry {
                mon,
                ram_mb,
                vram_mb,
                screensaver_active,
            } => format!(
                "TELE|{}|{}|{}|{}|{}|{:.1}|{}|{}|{:.1}|{:.1}|{}|{}|{}\n",
                mon.width,
                mon.height,
                clean_field(&mon.state),
                clean_field(&mon.render_path),
                mon.hw_decode as u8,
                mon.fps,
                mon.video_w,
                mon.video_h,
                ram_mb,
                vram_mb,
                *screensaver_active as u8,
                clean_field(&mon.device_name),
                clean_field(&mon.video_path),
            ),
            Self::VideoEof => "EOF\n".to_string(),
            Self::GpuLost => "GPU_LOST\n".to_string(),
            Self::ScreensaverExited => "SS_EXITED\n".to_string(),
            Self::ProcessExited { .. } => String::new(),
        }
    }

    pub fn deserialize(line: &str) -> Option<Self> {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            return None;
        }
        let mut head = trimmed.splitn(2, '|');
        let tag = head.next()?;
        let rest = head.next().unwrap_or("");
        match tag {
            "READY" => {
                let parts: Vec<&str> = rest.splitn(5, '|').collect();
                if parts.len() != 5 {
                    return None;
                }
                Some(Self::Ready {
                    is_low_power_gpu: parts[0] == "1",
                    host_hwnd_raw: parts[1].parse().unwrap_or(0),
                    ss_hwnd_raw: parts[2].parse().unwrap_or(0),
                    topology_label: parts[3].to_string(),
                    adapter_name: parts[4].to_string(),
                })
            }
            "HOST" => {
                let parts: Vec<&str> = rest.splitn(3, '|').collect();
                if parts.len() != 3 {
                    return None;
                }
                Some(Self::HostInfo {
                    host_hwnd_raw: parts[0].parse().unwrap_or(0),
                    ss_hwnd_raw: parts[1].parse().unwrap_or(0),
                    topology_label: parts[2].to_string(),
                })
            }
            "TELE" => {
                let parts: Vec<&str> = rest.splitn(13, '|').collect();
                if parts.len() != 13 {
                    return None;
                }
                Some(Self::Telemetry {
                    mon: MonitorStatusSnapshot {
                        width: parts[0].parse().unwrap_or(0),
                        height: parts[1].parse().unwrap_or(0),
                        state: parts[2].to_string(),
                        render_path: parts[3].to_string(),
                        hw_decode: parts[4] == "1",
                        fps: parts[5].parse().unwrap_or(0.0),
                        video_w: parts[6].parse().unwrap_or(0),
                        video_h: parts[7].parse().unwrap_or(0),
                        device_name: parts[11].to_string(),
                        video_path: parts[12].to_string(),
                    },
                    ram_mb: parts[8].parse().unwrap_or(0.0),
                    vram_mb: parts[9].parse().unwrap_or(0.0),
                    screensaver_active: parts[10] == "1",
                })
            }
            "EOF" => Some(Self::VideoEof),
            "GPU_LOST" => Some(Self::GpuLost),
            "SS_EXITED" => Some(Self::ScreensaverExited),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RendererSnapshot {
    pub adapter_name: String,
    pub is_low_power_gpu: bool,
    pub topology_label: String,
    pub host_hwnd_raw: isize,
    pub ss_hwnd_raw: isize,
    pub ram_mb: f32,
    pub vram_mb: f32,
    pub screensaver_active: bool,
    pub primary: Option<MonitorStatusSnapshot>,
}

struct ActiveChild {
    child: Child,
    cmd_tx: Sender<RendererCmd>,
    expected_exit: Arc<AtomicBool>,
}

/// Parent-side supervisor in the lightweight Agent daemon.
/// Manages the on-demand `--renderer` child process inside a Win32 Job Object so Deep Sleep
/// reclaims 100% of GPU/MF memory via OS process termination and crashes never kill the tray.
pub struct RendererSupervisor {
    job: HANDLE,
    ctrl_hwnd_raw: isize,
    event_msg_id: u32,
    active: Option<ActiveChild>,
    snapshot: Arc<RwLock<RendererSnapshot>>,
    event_tx: Sender<RendererEvent>,
    event_rx: Receiver<RendererEvent>,
    crash_times: Vec<Instant>,
}

impl RendererSupervisor {
    pub fn new(ctrl_hwnd: HWND, event_msg_id: u32) -> Self {
        let job = unsafe { create_kill_on_close_job() };
        let (event_tx, event_rx) = mpsc::channel();
        Self {
            job,
            ctrl_hwnd_raw: ctrl_hwnd.0 as isize,
            event_msg_id,
            active: None,
            snapshot: Arc::new(RwLock::new(RendererSnapshot::default())),
            event_tx,
            event_rx,
            crash_times: Vec::new(),
        }
    }

    pub fn is_running(&self) -> bool {
        self.active.is_some()
    }

    pub fn snapshot(&self) -> RendererSnapshot {
        self.snapshot
            .read()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    pub fn host_hwnd(&self) -> HWND {
        let raw = self
            .snapshot
            .read()
            .map(|s| s.host_hwnd_raw)
            .unwrap_or(0);
        HWND(raw as *mut _)
    }

    pub fn screensaver_hwnd(&self) -> HWND {
        let raw = self.snapshot.read().map(|s| s.ss_hwnd_raw).unwrap_or(0);
        HWND(raw as *mut _)
    }

    /// Returns `true` if recent unexpected renderer crashes exceed the burst guard (4 in 30s).
    pub fn is_crash_throttled(&mut self) -> bool {
        let now = Instant::now();
        self.crash_times
            .retain(|t| now.duration_since(*t) < Duration::from_secs(30));
        self.crash_times.len() >= 4
    }

    pub fn record_unexpected_crash(&mut self) {
        self.crash_times.push(Instant::now());
    }

    pub fn reset_crash_history(&mut self) {
        self.crash_times.clear();
    }

    /// Spawns `tinyflow.exe --renderer` lazily on wake from Deep Sleep with two dedicated
    /// unidirectional Named Pipes (`c2r` commands, `r2c` events) and attaches it to the Job Object.
    pub fn ensure_spawned(
        &mut self,
        initial_apply: RendererApplyParams,
        initial_state: PlaybackState,
        initial_fps_cap: u32,
    ) -> bool {
        if self.active.is_some() {
            return true;
        }
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let pid = std::process::id();
        let gen = PIPE_GEN.fetch_add(1, Ordering::Relaxed);
        let pipe_base = format!(r"\\.\pipe\TinyFlow_Rend_{}_{}", pid, gen);
        let c2r_name = format!("{}_c2r", pipe_base);
        let r2c_name = format!("{}_r2c", pipe_base);

        let c2r_pipe = unsafe {
            let h = HSTRING::from(&c2r_name);
            CreateNamedPipeW(
                &h,
                PIPE_ACCESS_OUTBOUND,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                1,
                16 * 1024,
                4096,
                0,
                None,
            )
        };
        if c2r_pipe == INVALID_HANDLE_VALUE {
            return false;
        }
        let r2c_pipe = unsafe {
            let h = HSTRING::from(&r2c_name);
            CreateNamedPipeW(
                &h,
                PIPE_ACCESS_INBOUND,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                1,
                4096,
                16 * 1024,
                0,
                None,
            )
        };
        if r2c_pipe == INVALID_HANDLE_VALUE {
            unsafe {
                let _ = CloseHandle(c2r_pipe);
            }
            return false;
        }

        let child = match Command::new(exe)
            .args([
                "--renderer",
                "--pipe",
                &pipe_base,
                "--parent-pid",
                &pid.to_string(),
            ])
            .spawn()
        {
            Ok(c) => c,
            Err(_) => {
                unsafe {
                    let _ = CloseHandle(c2r_pipe);
                    let _ = CloseHandle(r2c_pipe);
                }
                return false;
            }
        };

        if !self.job.is_invalid() {
            unsafe {
                let proc_h = HANDLE(child.as_raw_handle());
                let _ = AssignProcessToJobObject(self.job, proc_h);
            }
        }

        let (cmd_tx, cmd_rx) = mpsc::channel::<RendererCmd>();
        let _ = cmd_tx.send(RendererCmd::Apply(initial_apply));
        let _ = cmd_tx.send(RendererCmd::State {
            desired: initial_state,
            fps_cap: initial_fps_cap,
        });

        let expected_exit = Arc::new(AtomicBool::new(false));
        let c2r_raw = c2r_pipe.0 as isize;
        let _ = thread::Builder::new()
            .name("tinyflow-rend-tx".to_string())
            .stack_size(256 * 1024)
            .spawn(move || {
                let pipe = HANDLE(c2r_raw as *mut _);
                let connected = unsafe {
                    ConnectNamedPipe(pipe, None).is_ok()
                        || windows::Win32::Foundation::GetLastError() == ERROR_PIPE_CONNECTED
                };
                if connected {
                    while let Ok(cmd) = cmd_rx.recv() {
                        let wire = cmd.serialize();
                        let is_shutdown = matches!(cmd, RendererCmd::Shutdown);
                        if !write_all_pipe(pipe, wire.as_bytes()) || is_shutdown {
                            break;
                        }
                    }
                    unsafe {
                        let _ = DisconnectNamedPipe(pipe);
                    }
                }
                unsafe {
                    let _ = CloseHandle(pipe);
                }
            });

        let r2c_raw = r2c_pipe.0 as isize;
        let snap_clone = Arc::clone(&self.snapshot);
        let ev_tx = self.event_tx.clone();
        let notify_raw = self.ctrl_hwnd_raw;
        let msg_id = self.event_msg_id;
        let expected_clone = Arc::clone(&expected_exit);
        let _ = thread::Builder::new()
            .name("tinyflow-rend-rx".to_string())
            .stack_size(256 * 1024)
            .spawn(move || {
                let pipe = HANDLE(r2c_raw as *mut _);
                let connected = unsafe {
                    ConnectNamedPipe(pipe, None).is_ok()
                        || windows::Win32::Foundation::GetLastError() == ERROR_PIPE_CONNECTED
                };
                if connected {
                    let mut buf = [0u8; 4096];
                    let mut acc = String::new();
                    loop {
                        let mut read = 0u32;
                        let ok = unsafe {
                            ReadFile(pipe, Some(&mut buf), Some(&mut read), None).is_ok()
                        };
                        if !ok || read == 0 {
                            break;
                        }
                        acc.push_str(&String::from_utf8_lossy(&buf[..read as usize]));
                        while let Some(pos) = acc.find('\n') {
                            let line: String = acc.drain(..=pos).collect();
                            if let Some(ev) = RendererEvent::deserialize(&line) {
                                let should_notify = apply_event_to_snapshot(&snap_clone, &ev);
                                if should_notify {
                                    let _ = ev_tx.send(ev);
                                    unsafe {
                                        let _ = PostMessageW(
                                            HWND(notify_raw as *mut _),
                                            msg_id,
                                            WPARAM(0),
                                            LPARAM(0),
                                        );
                                    }
                                }
                            }
                        }
                    }
                    unsafe {
                        let _ = DisconnectNamedPipe(pipe);
                    }
                }
                unsafe {
                    let _ = CloseHandle(pipe);
                }
                let expected = expected_clone.load(Ordering::Acquire);
                if let Ok(mut s) = snap_clone.write() {
                    s.ram_mb = 0.0;
                    s.vram_mb = 0.0;
                    s.host_hwnd_raw = 0;
                    s.ss_hwnd_raw = 0;
                    s.screensaver_active = false;
                    s.primary = None;
                }
                let _ = ev_tx.send(RendererEvent::ProcessExited { expected });
                unsafe {
                    let _ = PostMessageW(
                        HWND(notify_raw as *mut _),
                        msg_id,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            });

        self.active = Some(ActiveChild {
            child,
            cmd_tx,
            expected_exit,
        });
        true
    }

    pub fn send(&self, cmd: RendererCmd) {
        if let Some(ref active) = self.active {
            let _ = active.cmd_tx.send(cmd);
        }
    }

    pub fn drain_events(&mut self) -> Vec<RendererEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.event_rx.try_recv() {
            if matches!(ev, RendererEvent::ProcessExited { .. }) {
                if let Some(mut active) = self.active.take() {
                    let _ = active.child.try_wait();
                }
            }
            out.push(ev);
        }
        out
    }

    /// Gracefully terminates the `--renderer` child process for true OS-level 0 MB VRAM Deep Sleep.
    pub fn shutdown_graceful(&mut self) {
        let Some(mut active) = self.active.take() else {
            return;
        };
        active.expected_exit.store(true, Ordering::Release);
        let _ = active.cmd_tx.send(RendererCmd::Shutdown);
        drop(active.cmd_tx);

        let deadline = Instant::now() + Duration::from_millis(700);
        let mut exited = false;
        while Instant::now() < deadline {
            match active.child.try_wait() {
                Ok(Some(_)) => {
                    exited = true;
                    break;
                }
                Ok(None) => thread::sleep(Duration::from_millis(15)),
                Err(_) => break,
            }
        }
        if !exited {
            let _ = active.child.kill();
            let _ = active.child.wait();
        }
        if let Ok(mut s) = self.snapshot.write() {
            s.ram_mb = 0.0;
            s.vram_mb = 0.0;
            s.host_hwnd_raw = 0;
            s.ss_hwnd_raw = 0;
            s.screensaver_active = false;
            s.primary = None;
        }
    }
}

impl Drop for RendererSupervisor {
    fn drop(&mut self) {
        self.shutdown_graceful();
        if !self.job.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.job);
            }
        }
    }
}

fn apply_event_to_snapshot(
    snap: &Arc<RwLock<RendererSnapshot>>,
    ev: &RendererEvent,
) -> bool {
    match ev {
        RendererEvent::Ready {
            adapter_name,
            is_low_power_gpu,
            topology_label,
            host_hwnd_raw,
            ss_hwnd_raw,
        } => {
            if let Ok(mut s) = snap.write() {
                s.adapter_name = adapter_name.clone();
                s.is_low_power_gpu = *is_low_power_gpu;
                s.topology_label = topology_label.clone();
                s.host_hwnd_raw = *host_hwnd_raw;
                s.ss_hwnd_raw = *ss_hwnd_raw;
            }
            true
        }
        RendererEvent::HostInfo {
            topology_label,
            host_hwnd_raw,
            ss_hwnd_raw,
        } => {
            if let Ok(mut s) = snap.write() {
                s.topology_label = topology_label.clone();
                s.host_hwnd_raw = *host_hwnd_raw;
                s.ss_hwnd_raw = *ss_hwnd_raw;
            }
            false
        }
        RendererEvent::Telemetry {
            mon,
            ram_mb,
            vram_mb,
            screensaver_active,
        } => {
            if let Ok(mut s) = snap.write() {
                s.ram_mb = *ram_mb;
                s.vram_mb = *vram_mb;
                s.screensaver_active = *screensaver_active;
                s.primary = Some(mon.clone());
            }
            false
        }
        RendererEvent::VideoEof
        | RendererEvent::GpuLost
        | RendererEvent::ScreensaverExited
        | RendererEvent::ProcessExited { .. } => true,
    }
}

unsafe fn create_kill_on_close_job() -> HANDLE {
    let Ok(job) = CreateJobObjectW(None, None) else {
        return INVALID_HANDLE_VALUE;
    };
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let ok = SetInformationJobObject(
        job,
        JobObjectExtendedLimitInformation,
        &info as *const _ as *const _,
        std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
    )
    .is_ok();
    if ok {
        job
    } else {
        let _ = CloseHandle(job);
        INVALID_HANDLE_VALUE
    }
}

fn write_all_pipe(pipe: HANDLE, mut bytes: &[u8]) -> bool {
    while !bytes.is_empty() {
        let mut written = 0u32;
        let ok = unsafe { WriteFile(pipe, Some(bytes), Some(&mut written), None).is_ok() };
        if !ok || written == 0 {
            return false;
        }
        bytes = &bytes[written as usize..];
    }
    true
}

// =================================================================================================
// Child Renderer Process (`tinyflow.exe --renderer --pipe <base> --parent-pid <pid>`)
// =================================================================================================

struct ChildSlot {
    desc: MonitorDescriptor,
    host: WallpaperHostWindow,
    player: MonitorPlayer,
}

struct ChildRendererState {
    ctrl_hwnd: HWND,
    cmd_rx: Receiver<RendererCmd>,
    ev_tx: Sender<RendererEvent>,
    gpu: Option<Arc<GpuContext>>,
    topology: DesktopTopology,
    slot: Option<ChildSlot>,
    params: RendererApplyParams,
    desired_state: PlaybackState,
    desired_fps_cap: u32,
    effective_eco_qos: bool,
    screensaver: Option<ScreensaverWindow>,
    screensaver_active: bool,
}

thread_local! {
    static CHILD_STATE: RefCell<Option<ChildRendererState>> = const { RefCell::new(None) };
}

fn connect_client_pipe(name: &str, access: u32) -> Option<HANDLE> {
    let hname = HSTRING::from(name);
    for _ in 0..40 {
        let h = unsafe {
            CreateFileW(
                &hname,
                access,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };
        if let Ok(handle) = h {
            if handle != INVALID_HANDLE_VALUE {
                return Some(handle);
            }
        }
        unsafe {
            let _ = WaitNamedPipeW(&hname, 50);
        }
        thread::sleep(Duration::from_millis(25));
    }
    None
}

/// Entry point for the isolated `--renderer` child process.
/// Owns Media Foundation, D3D11, DXGI, DirectComposition, wallpaper host window, and playback worker.
pub fn run_renderer_process(pipe_base: &str, parent_pid: u32) {
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        if MFStartup(MF_VERSION, MFSTARTUP_LITE).is_err() {
            if com_ok {
                CoUninitialize();
            }
            return;
        }

        set_low_memory_priority();

        let c2r_name = format!("{}_c2r", pipe_base);
        let r2c_name = format!("{}_r2c", pipe_base);
        let Some(c2r_pipe) = connect_client_pipe(&c2r_name, FILE_GENERIC_READ.0) else {
            let _ = MFShutdown();
            if com_ok {
                CoUninitialize();
            }
            return;
        };
        let Some(r2c_pipe) = connect_client_pipe(&r2c_name, FILE_GENERIC_WRITE.0) else {
            let _ = CloseHandle(c2r_pipe);
            let _ = MFShutdown();
            if com_ok {
                CoUninitialize();
            }
            return;
        };

        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(renderer_ctrl_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: RENDERER_CTRL_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);

        let Ok(ctrl_hwnd) = CreateWindowExW(
            Default::default(),
            RENDERER_CTRL_CLASS,
            w!("TinyFlow Renderer"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            hinst,
            None,
        ) else {
            let _ = CloseHandle(c2r_pipe);
            let _ = CloseHandle(r2c_pipe);
            let _ = MFShutdown();
            if com_ok {
                CoUninitialize();
            }
            return;
        };

        let ctrl_raw = ctrl_hwnd.0 as isize;
        // Parent PID watchdog: guarantees immediate self-exit if Agent disappears unexpectedly.
        if parent_pid != 0 {
            let _ = thread::Builder::new()
                .name("tinyflow-parent-watch".to_string())
                .stack_size(128 * 1024)
                .spawn(move || {
                    if let Ok(ph) = OpenProcess(PROCESS_SYNCHRONIZE, false, parent_pid) {
                        let _ = WaitForSingleObject(ph, INFINITE);
                        let _ = CloseHandle(ph);
                        let _ = PostMessageW(
                            HWND(ctrl_raw as *mut _),
                            WM_DESTROY,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                });
        }

        // Event writer thread (`r2c_pipe`)
        let (ev_tx, ev_rx) = mpsc::channel::<RendererEvent>();
        let r2c_raw = r2c_pipe.0 as isize;
        let _ = thread::Builder::new()
            .name("tinyflow-child-tx".to_string())
            .stack_size(256 * 1024)
            .spawn(move || {
                let pipe = HANDLE(r2c_raw as *mut _);
                while let Ok(ev) = ev_rx.recv() {
                    let wire = ev.serialize();
                    if wire.is_empty() {
                        continue;
                    }
                    if !write_all_pipe(pipe, wire.as_bytes()) {
                        break;
                    }
                }
                let _ = CloseHandle(pipe);
            });

        // Command reader thread (`c2r_pipe`)
        let (cmd_tx, cmd_rx) = mpsc::channel::<RendererCmd>();
        let c2r_raw = c2r_pipe.0 as isize;
        let _ = thread::Builder::new()
            .name("tinyflow-child-rx".to_string())
            .stack_size(256 * 1024)
            .spawn(move || {
                use std::os::windows::io::FromRawHandle;
                let file = std::fs::File::from_raw_handle(c2r_raw as *mut std::ffi::c_void);
                let mut reader = BufReader::new(file);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            if let Some(cmd) = RendererCmd::deserialize(&line) {
                                let shutdown = matches!(cmd, RendererCmd::Shutdown);
                                let _ = cmd_tx.send(cmd);
                                let _ = PostMessageW(
                                    HWND(ctrl_raw as *mut _),
                                    WM_RENDERER_CMD,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                                if shutdown {
                                    break;
                                }
                            }
                        }
                    }
                }
                let _ = PostMessageW(
                    HWND(ctrl_raw as *mut _),
                    WM_DESTROY,
                    WPARAM(0),
                    LPARAM(0),
                );
            });

        let state = ChildRendererState {
            ctrl_hwnd,
            cmd_rx,
            ev_tx,
            gpu: None,
            topology: DesktopTopology::FallbackBottom,
            slot: None,
            params: RendererApplyParams {
                video_path: String::new(),
                scale_mode: ScaleMode::Cover,
                cover_offset_x: 50,
                dim_percent: 0,
                fps_cap: 30,
                speed_percent: 100,
                notify_eof: false,
                prefer_igpu: true,
                eco_qos: true,
            },
            desired_state: PlaybackState::Paused,
            desired_fps_cap: 30,
            effective_eco_qos: false,
            screensaver: None,
            screensaver_active: false,
        };
        CHILD_STATE.with(|cell| {
            *cell.borrow_mut() = Some(state);
        });

        let _ = SetTimer(ctrl_hwnd, TIMER_RENDERER_TELEMETRY, 1000, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = KillTimer(ctrl_hwnd, TIMER_RENDERER_TELEMETRY);
        let _ = KillTimer(ctrl_hwnd, TIMER_SS_FADE_DONE);
        CHILD_STATE.with(|cell| {
            if let Some(mut st) = cell.borrow_mut().take() {
                st.screensaver = None;
                st.slot = None;
                st.gpu = None;
            }
        });
        let _ = DestroyWindow(ctrl_hwnd);
        let _ = MFShutdown();
        if com_ok {
            CoUninitialize();
        }
    }
}

impl ChildRendererState {
    fn ensure_gpu_and_slot(&mut self) {
        if self.gpu.is_none() {
            let primary_rc = primary_monitor().map(|m| m.rect);
            match GpuContext::new_for_display(self.params.prefer_igpu, primary_rc) {
                Ok(g) => {
                    self.gpu = Some(Arc::new(g));
                }
                Err(_) => {
                    let _ = self.ev_tx.send(RendererEvent::GpuLost);
                    return;
                }
            }
        }
        if self.slot.is_none() {
            self.rebuild_slot();
        }
        if let Some(ref gpu) = self.gpu {
            let host_hwnd_raw = self
                .slot
                .as_ref()
                .map(|s| s.host.hwnd.0 as isize)
                .unwrap_or(0);
            let _ = self.ev_tx.send(RendererEvent::Ready {
                adapter_name: gpu.adapter_name.clone(),
                is_low_power_gpu: gpu.is_low_power_gpu,
                topology_label: self.topology.label().to_string(),
                host_hwnd_raw,
                ss_hwnd_raw: 0,
            });
        }
    }

    fn rebuild_slot(&mut self) {
        self.slot = None;
        let Some(ref gpu) = self.gpu else {
            return;
        };
        let anchor = probe_desktop_anchor();
        self.topology = anchor.topology;
        let Some(desc) = primary_monitor() else {
            return;
        };
        if let Ok(host) = WallpaperHostWindow::create(&anchor, &desc) {
            let player = MonitorPlayer::spawn(
                Arc::clone(gpu),
                host.hwnd,
                self.ctrl_hwnd,
                WM_RENDERER_GPU_LOST,
                WM_RENDERER_VIDEO_EOF,
                desc.width() as u32,
                desc.height() as u32,
                self.params.video_path.clone(),
                self.params.scale_mode,
                self.params.cover_offset_x,
                self.params.dim_percent,
                self.desired_state,
                self.desired_fps_cap,
                self.params.speed_percent,
                self.params.notify_eof,
            );
            let host_raw = host.hwnd.0 as isize;
            self.slot = Some(ChildSlot { desc, host, player });
            let _ = self.ev_tx.send(RendererEvent::HostInfo {
                topology_label: self.topology.label().to_string(),
                host_hwnd_raw: host_raw,
                ss_hwnd_raw: 0,
            });
        }
    }

    fn sync_effective_eco_qos(&mut self) {
        // When an over-spec video falls back to CPU software decode (e.g. >4096px wide H.264),
        // Media Foundation spawns internal decoder worker threads that inherit process-wide EcoQoS.
        // Temporarily lift EcoQoS on `--renderer` during active software decode so those threads
        // run at full speed instead of stalling on E-cores, then re-arm immediately when paused
        // or back on hardware decode.
        let state_active = matches!(
            self.desired_state,
            PlaybackState::Active | PlaybackState::EcoThrottled
        ) || self.screensaver_active;
        let sw_active = state_active
            && self.slot.as_ref().is_some_and(|s| {
                let snap = s.player.snapshot();
                snap.video_w > 0 && !snap.hw_decode
            });
        let want_eco = self.params.eco_qos && !sw_active;
        if self.effective_eco_qos != want_eco {
            self.effective_eco_qos = want_eco;
            set_eco_qos(want_eco);
        }
    }

    fn handle_apply(&mut self, next: RendererApplyParams) {
        let gpu_pref_changed = self.gpu.is_some() && self.params.prefer_igpu != next.prefer_igpu;
        self.params = next;
        self.sync_effective_eco_qos();
        if gpu_pref_changed {
            self.slot = None;
            self.gpu = None;
        }
        let was_uninit = self.gpu.is_none() || self.slot.is_none();
        self.ensure_gpu_and_slot();
        if !was_uninit {
            if let Some(ref slot) = self.slot {
                slot.player.set_notify_eof(self.params.notify_eof);
                slot.player.update_config(
                    self.params.video_path.clone(),
                    self.params.scale_mode,
                    self.params.cover_offset_x,
                    self.params.dim_percent,
                    self.desired_fps_cap,
                    self.params.speed_percent,
                    slot.desc.width() as u32,
                    slot.desc.height() as u32,
                );
            }
        }
        self.emit_telemetry();
    }

    fn handle_state(&mut self, desired: PlaybackState, fps_cap: u32) {
        self.desired_state = desired;
        self.desired_fps_cap = fps_cap;
        if let Some(ref slot) = self.slot {
            slot.player.set_state(desired, fps_cap);
        }
        self.sync_effective_eco_qos();
        self.emit_telemetry();
    }

    fn handle_sync_geometry(&mut self, verify_health: bool) {
        if let Some(ref gpu) = self.gpu {
            if gpu.is_device_lost() {
                let _ = self.ev_tx.send(RendererEvent::GpuLost);
                return;
            }
        }
        let anchor = probe_desktop_anchor();
        let Some(new_desc) = primary_monitor() else {
            return;
        };
        if let Some(ref gpu) = self.gpu {
            gpu.refresh_hdr_status(Some(new_desc.rect));
        }

        let same_topology = anchor.topology == self.topology;
        let same_device = self
            .slot
            .as_ref()
            .is_some_and(|s| s.desc.device_name.eq_ignore_ascii_case(&new_desc.device_name));

        if !same_device {
            self.slot = None;
            self.gpu = None;
            self.ensure_gpu_and_slot();
            self.emit_telemetry();
            return;
        }
        if !same_topology {
            self.rebuild_slot();
            self.emit_telemetry();
            return;
        }

        if let Some(ref mut slot) = self.slot {
            if verify_health {
                if matches!(
                    slot.host.verify_and_repair(&anchor, &new_desc),
                    HostHealth::NeedsRebuild
                ) {
                    self.rebuild_slot();
                    self.emit_telemetry();
                    return;
                }
            } else {
                slot.host.reposition(&anchor, &new_desc);
            }
            slot.desc = new_desc;
            slot.player.update_config(
                self.params.video_path.clone(),
                self.params.scale_mode,
                self.params.cover_offset_x,
                self.params.dim_percent,
                self.desired_fps_cap,
                self.params.speed_percent,
                slot.desc.width() as u32,
                slot.desc.height() as u32,
            );
        }
        self.emit_telemetry();
    }

    fn handle_trim(&self) {
        let Some(ref gpu) = self.gpu else {
            crate::player::trim_working_set();
            return;
        };
        let active = self.slot.as_ref().is_some_and(|s| {
            matches!(
                s.player.snapshot().state,
                PlaybackState::Active | PlaybackState::EcoThrottled
            )
        });
        if active {
            gpu.trim_caches();
        } else {
            gpu.trim_vram();
        }
    }

    fn emit_telemetry(&mut self) {
        self.sync_effective_eco_qos();
        let Some(ref slot) = self.slot else {
            return;
        };
        let snap = slot.player.snapshot();
        let mon = MonitorStatusSnapshot {
            device_name: slot.desc.device_name.clone(),
            width: slot.desc.width(),
            height: slot.desc.height(),
            state: snap.state.label().to_string(),
            render_path: snap.render_path.label().to_string(),
            hw_decode: snap.hw_decode,
            fps: snap.fps,
            video_w: snap.video_w,
            video_h: snap.video_h,
            video_path: snap.video_path,
        };
        let ram_mb = current_working_set_mb();
        let vram_mb = self
            .gpu
            .as_ref()
            .map(|g| g.current_vram_mb())
            .unwrap_or(0.0);
        let _ = self.ev_tx.send(RendererEvent::Telemetry {
            mon,
            ram_mb,
            vram_mb,
            screensaver_active: self.screensaver_active,
        });
    }

    fn enter_screensaver(&mut self) {
        if self.screensaver_active {
            return;
        }
        unsafe {
            let _ = KillTimer(self.ctrl_hwnd, TIMER_SS_FADE_DONE);
        }
        self.screensaver = None;
        self.ensure_gpu_and_slot();
        let Some(ref slot) = self.slot else {
            return;
        };
        let desc = slot.desc.clone();
        if let Ok(ss) = ScreensaverWindow::create(&desc, self.ctrl_hwnd, WM_RENDERER_SS_DISMISS) {
            let ss_raw = ss.hwnd.0 as isize;
            let host_raw = slot.host.hwnd.0 as isize;
            slot.player.set_screensaver_hwnd(Some(ss.hwnd));
            // Ensure active smooth playback while screensaver is visible (even if desktop was occluded).
            slot.player
                .set_state(PlaybackState::Active, self.params.fps_cap);
            self.screensaver = Some(ss);
            self.screensaver_active = true;
            let _ = self.ev_tx.send(RendererEvent::HostInfo {
                topology_label: self.topology.label().to_string(),
                host_hwnd_raw: host_raw,
                ss_hwnd_raw: ss_raw,
            });
            self.emit_telemetry();
        }
    }

    fn begin_exit_screensaver(&mut self, notify_agent: bool) {
        if !self.screensaver_active && self.screensaver.is_none() {
            return;
        }
        self.screensaver_active = false;
        if let Some(ref ss) = self.screensaver {
            ss.begin_click_through_exit();
        }
        if let Some(ref slot) = self.slot {
            slot.player.begin_screensaver_fade_out();
        }
        unsafe {
            let _ = SetTimer(self.ctrl_hwnd, TIMER_SS_FADE_DONE, 340, None);
        }
        if notify_agent {
            let _ = self.ev_tx.send(RendererEvent::ScreensaverExited);
        }
        self.emit_telemetry();
    }

    fn finish_exit_screensaver(&mut self) {
        unsafe {
            let _ = KillTimer(self.ctrl_hwnd, TIMER_SS_FADE_DONE);
        }
        if let Some(ref slot) = self.slot {
            slot.player.set_screensaver_hwnd(None);
            let host_raw = slot.host.hwnd.0 as isize;
            let _ = self.ev_tx.send(RendererEvent::HostInfo {
                topology_label: self.topology.label().to_string(),
                host_hwnd_raw: host_raw,
                ss_hwnd_raw: 0,
            });
        }
        self.screensaver = None;
    }

    fn drain_cmds(&mut self) -> bool {
        while let Ok(cmd) = self.cmd_rx.try_recv() {
            match cmd {
                RendererCmd::Apply(p) => self.handle_apply(p),
                RendererCmd::State { desired, fps_cap } => self.handle_state(desired, fps_cap),
                RendererCmd::SyncGeometry => self.handle_sync_geometry(false),
                RendererCmd::VerifyHeal => self.handle_sync_geometry(true),
                RendererCmd::RebuildHost => {
                    self.rebuild_slot();
                    self.emit_telemetry();
                }
                RendererCmd::TrimVram => {
                    self.handle_trim();
                    self.emit_telemetry();
                }
                RendererCmd::ScreensaverEnter => {
                    self.enter_screensaver();
                }
                RendererCmd::ScreensaverExit => {
                    self.begin_exit_screensaver(false);
                }
                RendererCmd::Shutdown => return true,
            }
        }
        false
    }
}

unsafe extern "system" fn renderer_ctrl_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let handled = CHILD_STATE.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            return false;
        };
        let Some(st) = borrow.as_mut() else {
            return false;
        };
        match msg {
            WM_RENDERER_CMD => {
                if st.drain_cmds() {
                    PostQuitMessage(0);
                }
                true
            }
            WM_RENDERER_GPU_LOST => {
                let _ = st.ev_tx.send(RendererEvent::GpuLost);
                true
            }
            WM_RENDERER_VIDEO_EOF => {
                let _ = st.ev_tx.send(RendererEvent::VideoEof);
                true
            }
            WM_RENDERER_SS_DISMISS => {
                st.begin_exit_screensaver(true);
                true
            }
            WM_TIMER => {
                if wparam.0 == TIMER_RENDERER_TELEMETRY {
                    st.emit_telemetry();
                } else if wparam.0 == TIMER_SS_FADE_DONE {
                    st.finish_exit_screensaver();
                }
                true
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                true
            }
            _ => false,
        }
    });
    if handled {
        LRESULT(0)
    } else {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renderer_protocol_roundtrips_commands_and_events() {
        let apply = RendererCmd::Apply(RendererApplyParams {
            video_path: r"D:\wall\sunset 2k.mp4".to_string(),
            scale_mode: ScaleMode::Cover,
            cover_offset_x: 72,
            dim_percent: 15,
            fps_cap: 60,
            speed_percent: 100,
            notify_eof: true,
            prefer_igpu: true,
            eco_qos: false,
        });
        assert_eq!(RendererCmd::deserialize(&apply.serialize()), Some(apply));

        let st = RendererCmd::State {
            desired: PlaybackState::EcoThrottled,
            fps_cap: 24,
        };
        assert_eq!(RendererCmd::deserialize(&st.serialize()), Some(st));
        assert_eq!(
            RendererCmd::deserialize(&RendererCmd::ScreensaverEnter.serialize()),
            Some(RendererCmd::ScreensaverEnter)
        );
        assert_eq!(
            RendererCmd::deserialize(&RendererCmd::Shutdown.serialize()),
            Some(RendererCmd::Shutdown)
        );

        let ready = RendererEvent::Ready {
            adapter_name: "Intel(R) Iris(R) Xe Graphics".to_string(),
            is_low_power_gpu: true,
            topology_label: "Win11 24H2+ RaisedDesktop".to_string(),
            host_hwnd_raw: 0x12345,
            ss_hwnd_raw: 0x67890,
        };
        assert_eq!(RendererEvent::deserialize(&ready.serialize()), Some(ready));

        let tele = RendererEvent::Telemetry {
            mon: MonitorStatusSnapshot {
                device_name: r"\\.\DISPLAY1".to_string(),
                width: 2560,
                height: 1440,
                state: "Active".to_string(),
                render_path: "NV12 MPO".to_string(),
                hw_decode: true,
                fps: 60.0,
                video_w: 2560,
                video_h: 1440,
                video_path: r"D:\wall\sunset.mp4".to_string(),
            },
            ram_mb: 34.5,
            vram_mb: 118.0,
            screensaver_active: true,
        };
        assert_eq!(RendererEvent::deserialize(&tele.serialize()), Some(tele));
    }
}
