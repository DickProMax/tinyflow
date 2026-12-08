#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod desktop;
mod icon;
mod ipc;
mod player;
mod tray;

use std::cell::RefCell;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, RwLock};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MFSTARTUP_LITE, MF_VERSION};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, KillTimer, PostQuitMessage,
    RegisterClassExW, RegisterWindowMessageW, SetTimer, TranslateMessage, MSG, WM_APP, WM_COMMAND,
    WM_DESTROY, WM_DISPLAYCHANGE, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_RBUTTONUP, WM_TIMER,
    WNDCLASSEXW, WS_OVERLAPPED,
};

use config::AppConfig;
use desktop::host::{probe_desktop_anchor, DesktopTopology, WallpaperHostWindow};
use desktop::{enumerate_monitors, MonitorDescriptor};
use ipc::{DaemonTelemetry, IpcCommand, MonitorStatusSnapshot};
use player::gpu::GpuContext;
use player::worker::MonitorPlayer;
use player::{current_working_set_mb, set_eco_qos, PlaybackState};
use tray::{
    pick_video_file, TrayIcon, CMD_OPEN_SETTINGS, CMD_PICK_VIDEO, CMD_QUIT, CMD_REATTACH,
    CMD_TOGGLE_PAUSE, CMD_TRIM_VRAM, WM_TRAY_ICON,
};

const CTRL_CLASS: PCWSTR = w!("TinyFlowControllerWindow");
const WM_IPC_WAKE: u32 = WM_APP + 20;
const TIMER_TELEMETRY: usize = 1;

struct MonitorSlot {
    desc: MonitorDescriptor,
    _host: WallpaperHostWindow,
    player: MonitorPlayer,
}

struct DaemonState {
    ctrl_hwnd: HWND,
    config: AppConfig,
    gpu: Arc<GpuContext>,
    topology: DesktopTopology,
    slots: Vec<MonitorSlot>,
    tray: TrayIcon,
    ipc_rx: Receiver<IpcCommand>,
    telemetry: Arc<RwLock<DaemonTelemetry>>,
    taskbar_created_msg: u32,
}

thread_local! {
    static DAEMON: RefCell<Option<DaemonState>> = const { RefCell::new(None) };
}

fn main() {
    let args: Vec<String> = std::env::args().collect();

    // CLI helper mode: pass a video path directly via `tinyflow.exe --video <path>`
    if let Some(pos) = args.iter().position(|a| a == "--video") {
        if let Some(path) = args.get(pos + 1) {
            let mut cfg = AppConfig::load();
            cfg.video_path = path.clone();
            cfg.add_to_library(path);
            let _ = cfg.save();
            if ipc::send_command("RELOAD").is_some() {
                return;
            }
        }
    }

    if args.iter().any(|a| a == "--settings") {
        // M3 will launch the isolated Win11 Mica visual settings window here.
        let _ = ipc::send_command("OPEN_SETTINGS");
        return;
    }

    run_daemon();
}

fn run_daemon() {
    unsafe {
        // Single-instance guard: if already running, tell daemon to open settings & exit cleanly.
        let mutex = CreateMutexW(None, true, w!("Local\\TinyFlow_Daemon_Mutex_v1"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = ipc::send_command("OPEN_SETTINGS");
            if let Ok(h) = mutex {
                let _ = CloseHandle(h);
            }
            return;
        }

        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if MFStartup(MF_VERSION, MFSTARTUP_LITE).is_err() {
            CoUninitialize();
            return;
        }

        let config = AppConfig::load();
        if config.eco_qos {
            set_eco_qos(true);
        }

        let Ok(gpu) = GpuContext::new(config.prefer_igpu) else {
            let _ = MFShutdown();
            CoUninitialize();
            return;
        };
        let gpu = Arc::new(gpu);

        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(ctrl_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: CTRL_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);

        let Ok(ctrl_hwnd) = CreateWindowExW(
            Default::default(),
            CTRL_CLASS,
            w!("TinyFlow Controller"),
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
            let _ = MFShutdown();
            CoUninitialize();
            return;
        };

        let taskbar_created_msg = RegisterWindowMessageW(w!("TaskbarCreated"));
        let tray = TrayIcon::new(ctrl_hwnd);

        let (ipc_tx, ipc_rx) = mpsc::channel();
        let telemetry = Arc::new(RwLock::new(DaemonTelemetry::default()));
        ipc::spawn_ipc_server(ipc_tx, Arc::clone(&telemetry), ctrl_hwnd.0 as isize, WM_IPC_WAKE);

        let (topology, slots) = build_monitor_slots(&gpu, &config);

        let mut state = DaemonState {
            ctrl_hwnd,
            config,
            gpu,
            topology,
            slots,
            tray,
            ipc_rx,
            telemetry,
            taskbar_created_msg,
        };
        state.refresh_telemetry();

        DAEMON.with(|cell| {
            *cell.borrow_mut() = Some(state);
        });

        // Light 2s telemetry heartbeat (idle when Paused/Hibernated; negligible cost).
        let _ = SetTimer(ctrl_hwnd, TIMER_TELEMETRY, 2000, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = KillTimer(ctrl_hwnd, TIMER_TELEMETRY);
        DAEMON.with(|cell| {
            *cell.borrow_mut() = None;
        });

        let _ = MFShutdown();
        CoUninitialize();
        if let Ok(h) = mutex {
            let _ = CloseHandle(h);
        }
    }
}

fn build_monitor_slots(
    gpu: &Arc<GpuContext>,
    config: &AppConfig,
) -> (DesktopTopology, Vec<MonitorSlot>) {
    let anchor = probe_desktop_anchor();
    let monitors = enumerate_monitors();
    let mut slots = Vec::with_capacity(monitors.len());

    let initial_state = if config.manual_paused {
        PlaybackState::Paused
    } else {
        PlaybackState::Active
    };

    for desc in monitors {
        if let Ok(host) = WallpaperHostWindow::create(&anchor, &desc) {
            let video = config.video_for_monitor(&desc.device_name).to_string();
            let player = MonitorPlayer::spawn(
                Arc::clone(gpu),
                host.hwnd,
                desc.width() as u32,
                desc.height() as u32,
                video,
                config.scale_mode,
                initial_state,
                config.fps_cap,
            );
            slots.push(MonitorSlot {
                desc,
                _host: host,
                player,
            });
        }
    }

    (anchor.topology, slots)
}

impl DaemonState {
    fn apply_config(&mut self, new_cfg: AppConfig) {
        let gpu_pref_changed = self.config.prefer_igpu != new_cfg.prefer_igpu;
        let eco_changed = self.config.eco_qos != new_cfg.eco_qos;
        self.config = new_cfg;

        if eco_changed {
            set_eco_qos(self.config.eco_qos);
        }

        if gpu_pref_changed {
            if let Ok(new_gpu) = GpuContext::new(self.config.prefer_igpu) {
                self.slots.clear();
                self.gpu = Arc::new(new_gpu);
                let (topology, slots) = build_monitor_slots(&self.gpu, &self.config);
                self.topology = topology;
                self.slots = slots;
                self.refresh_telemetry();
                return;
            }
        }

        let state = if self.config.manual_paused {
            PlaybackState::Paused
        } else {
            PlaybackState::Active
        };

        for slot in &self.slots {
            let video = self
                .config
                .video_for_monitor(&slot.desc.device_name)
                .to_string();
            slot.player.update(
                video,
                self.config.scale_mode,
                state,
                self.config.fps_cap,
                slot.desc.width() as u32,
                slot.desc.height() as u32,
            );
        }
        self.refresh_telemetry();
    }

    fn rebuild_hosts(&mut self) {
        self.slots.clear();
        let (topology, slots) = build_monitor_slots(&self.gpu, &self.config);
        self.topology = topology;
        self.slots = slots;
        self.refresh_telemetry();
    }

    fn handle_pick_video(&mut self) {
        if let Some(path) = pick_video_file(self.ctrl_hwnd) {
            self.config.video_path = path.clone();
            self.config.add_to_library(&path);
            self.config.manual_paused = false;
            let _ = self.config.save();
            let cfg = self.config.clone();
            self.apply_config(cfg);
        }
    }

    fn toggle_pause(&mut self) {
        self.config.manual_paused = !self.config.manual_paused;
        let _ = self.config.save();
        let cfg = self.config.clone();
        self.apply_config(cfg);
    }

    fn drain_ipc(&mut self) {
        let mut quit = false;
        while let Ok(cmd) = self.ipc_rx.try_recv() {
            match cmd {
                IpcCommand::ReloadConfig => {
                    let cfg = AppConfig::load();
                    self.apply_config(cfg);
                }
                IpcCommand::OpenSettings => {
                    // Temporary in M1 until M3 visual settings window lands: open quick video picker.
                    self.handle_pick_video();
                }
                IpcCommand::TogglePause => self.toggle_pause(),
                IpcCommand::ReattachDesktop => self.rebuild_hosts(),
                IpcCommand::TrimVram => self.gpu.trim_vram(),
                IpcCommand::Quit => quit = true,
            }
        }
        if quit {
            unsafe {
                PostQuitMessage(0);
            }
        }
    }

    fn refresh_telemetry(&mut self) {
        let mut mons = Vec::with_capacity(self.slots.len());
        for slot in &self.slots {
            let snap = slot.player.snapshot();
            mons.push(MonitorStatusSnapshot {
                index: slot.desc.index,
                device_name: slot.desc.device_name.clone(),
                left: slot.desc.rect.left,
                top: slot.desc.rect.top,
                width: slot.desc.width(),
                height: slot.desc.height(),
                is_primary: slot.desc.is_primary,
                state: snap.state.label().to_string(),
                render_path: snap.render_path.label().to_string(),
                hw_decode: snap.hw_decode,
                fps: snap.fps,
                video_w: snap.video_w,
                video_h: snap.video_h,
                video_path: snap.video_path,
            });
        }

        let mem_mb = current_working_set_mb();
        let tip = if self.config.manual_paused {
            format!("TinyFlow — 已暂停 ({:.1} MB)", mem_mb)
        } else if let Some(first) = mons.first() {
            format!(
                "TinyFlow — {} · {:.0}fps ({:.1} MB)",
                first.state, first.fps, mem_mb
            )
        } else {
            format!("TinyFlow ({:.1} MB)", mem_mb)
        };
        self.tray.set_tooltip(&tip);

        if let Ok(mut t) = self.telemetry.write() {
            t.topology = self.topology.label().to_string();
            t.adapter_name = self.gpu.adapter_name.clone();
            t.is_low_power_gpu = self.gpu.is_low_power_gpu;
            t.eco_qos_active = self.config.eco_qos;
            t.manual_paused = self.config.manual_paused;
            t.working_set_mb = mem_mb;
            t.monitors = mons;
        }
    }
}

unsafe extern "system" fn ctrl_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let handled = DAEMON.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(state) = borrow.as_mut() else {
            return false;
        };

        if msg == state.taskbar_created_msg && state.taskbar_created_msg != 0 {
            state.tray.re_add();
            state.rebuild_hosts();
            return true;
        }

        match msg {
            WM_TRAY_ICON => {
                let ev = (lparam.0 & 0xFFFF) as u32;
                if ev == WM_RBUTTONUP {
                    state.tray.show_context_menu(state.config.manual_paused);
                } else if ev == WM_LBUTTONDBLCLK || ev == WM_LBUTTONUP {
                    state.handle_pick_video();
                }
                true
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                match id {
                    CMD_OPEN_SETTINGS | CMD_PICK_VIDEO => state.handle_pick_video(),
                    CMD_TOGGLE_PAUSE => state.toggle_pause(),
                    CMD_REATTACH => state.rebuild_hosts(),
                    CMD_TRIM_VRAM => state.gpu.trim_vram(),
                    CMD_QUIT => PostQuitMessage(0),
                    _ => {}
                }
                true
            }
            WM_IPC_WAKE => {
                state.drain_ipc();
                true
            }
            WM_DISPLAYCHANGE => {
                state.rebuild_hosts();
                true
            }
            WM_TIMER => {
                if wparam.0 == TIMER_TELEMETRY {
                    state.refresh_telemetry();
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
