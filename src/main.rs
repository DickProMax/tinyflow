#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod desktop;
mod icon;
mod install;
mod ipc;
mod monitor;
mod player;
mod tray;
mod ui;

use std::cell::RefCell;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, RwLock};
use std::time::Instant;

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
    WM_DESTROY, WM_DISPLAYCHANGE, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_POWERBROADCAST, WM_RBUTTONUP,
    WM_TIMER, WM_WTSSESSION_CHANGE, WNDCLASSEXW, WS_OVERLAPPED,
};

use config::AppConfig;
use desktop::host::{probe_desktop_anchor, DesktopTopology, WallpaperHostWindow};
use desktop::{enumerate_monitors, MonitorDescriptor};
use ipc::{DaemonTelemetry, IpcCommand, MonitorStatusSnapshot};
use monitor::occlusion::compute_per_monitor_occlusion;
use monitor::power::PowerWatcher;
use monitor::{evaluate_eco_state, WinEventWatcher, WM_OCCLUSION_DIRTY};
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
const TIMER_OCCLUSION_DEBOUNCE: usize = 2;
const TIMER_HIBERNATE_CHECK: usize = 3;

struct MonitorSlot {
    desc: MonitorDescriptor,
    host: WallpaperHostWindow,
    player: MonitorPlayer,
    occluded_since: Option<Instant>,
}

struct DaemonState {
    ctrl_hwnd: HWND,
    config: AppConfig,
    gpu: Arc<GpuContext>,
    topology: DesktopTopology,
    slots: Vec<MonitorSlot>,
    tray: TrayIcon,
    power_watcher: PowerWatcher,
    _event_watcher: WinEventWatcher,
    ipc_rx: Receiver<IpcCommand>,
    telemetry: Arc<RwLock<DaemonTelemetry>>,
    taskbar_created_msg: u32,
    debounce_armed: bool,
    hibernate_timer_armed: bool,
}

thread_local! {
    static DAEMON: RefCell<Option<DaemonState>> = const { RefCell::new(None) };
}

fn main() {
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    let args: Vec<String> = std::env::args().collect();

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

    if args.iter().any(|a| a == "--install") {
        let autostart = args.iter().any(|a| a == "--autostart");
        let launch = !args.iter().any(|a| a == "--no-launch");
        let _ = install::install_self(autostart, launch);
        return;
    }

    if args.iter().any(|a| a == "--uninstall") {
        let silent = args.iter().any(|a| a == "--silent");
        let keep_cfg = args.iter().any(|a| a == "--keep-config");
        let _ = install::uninstall_self(!keep_cfg, !silent);
        return;
    }

    if args.iter().any(|a| a == "--settings") {
        ui::run_settings_window();
        return;
    }

    if let Some(pos) = args.iter().position(|a| a == "--self-test") {
        let video = args.get(pos + 1).map(|s| s.as_str()).unwrap_or("");
        run_self_test(video);
        return;
    }

    run_daemon();
}

/// Spawns `tinyflow.exe --settings` as an isolated short-lived process so closing the
/// Settings window reclaims 100% of UI memory via OS process exit.
fn launch_settings_process() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).arg("--settings").spawn();
    }
}

/// Non-invasive hardware pipeline verification (prints GPU, D3D11VA decode, MPO/VPBlt path & RAM).
fn run_self_test(video_path: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_POPUP,
    };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if MFStartup(MF_VERSION, MFSTARTUP_LITE).is_err() {
            eprintln!("MFStartup failed");
            CoUninitialize();
            return;
        }
    }

    let eco_ok = set_eco_qos(true);
    let anchor = probe_desktop_anchor();
    let monitors = enumerate_monitors();
    println!("=== TinyFlow Self-Test ===");
    println!("EcoQoS applied : {eco_ok}");
    println!("Desktop topo   : {}", anchor.topology.label());
    println!("Monitors found : {}", monitors.len());
    for m in &monitors {
        println!(
            "  [{}] {} {}x{} primary={} dpi={}",
            m.index,
            m.device_name,
            m.width(),
            m.height(),
            m.is_primary,
            m.dpi
        );
    }

    let gpu = match GpuContext::new(true) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("GpuContext::new failed: {e}");
            unsafe {
                let _ = MFShutdown();
                CoUninitialize();
            }
            return;
        }
    };
    println!(
        "GPU Adapter    : {} (low_power={})",
        gpu.adapter_name, gpu.is_low_power_gpu
    );
    println!("Idle RAM       : {:.1} MB", current_working_set_mb());

    if !video_path.is_empty() {
        match player::decoder::VideoDecoder::open(video_path, &gpu) {
            Ok(mut dec) => {
                println!(
                    "Video opened   : {}x{} @ {:.2} fps",
                    dec.width, dec.height, dec.native_fps
                );
                unsafe {
                    let hinst = GetModuleHandleW(None).unwrap_or_default();
                    let hwnd = CreateWindowExW(
                        WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW,
                        w!("STATIC"),
                        w!("TinyFlow SelfTest"),
                        WS_POPUP,
                        -2000,
                        -2000,
                        320,
                        180,
                        None,
                        None,
                        hinst,
                        None,
                    );
                    if let Ok(hwnd) = hwnd {
                        if let Ok(mut pres) = player::presenter::DirectCompPresenter::new(
                            &gpu,
                            hwnd,
                            320,
                            180,
                            config::ScaleMode::Cover,
                        ) {
                            let mut hw_frames = 0u32;
                            let mut sw_frames = 0u32;
                            for _ in 0..15 {
                                if let Ok(Some(frame)) = dec.read_next_frame(&gpu) {
                                    if frame.is_hw_decode {
                                        hw_frames += 1;
                                    } else {
                                        sw_frames += 1;
                                    }
                                    let _ = pres.present(&gpu, &frame);
                                }
                            }
                            println!("Decoded frames : hw={hw_frames}, sw={sw_frames}");
                            println!("Render path    : {}", pres.active_path().label());
                            if let Some(ref reason) = pres.last_mpo_fallback_reason {
                                println!("MPO fallback   : {reason}");
                            }
                            println!("Active RAM     : {:.1} MB", current_working_set_mb());
                            drop(dec);
                            pres.release_surfaces(&gpu);
                            gpu.trim_vram();
                            println!("Post-Trim RAM  : {:.1} MB", current_working_set_mb());
                        }
                        let _ = DestroyWindow(hwnd);
                    }
                }
            }
            Err(e) => eprintln!("VideoDecoder::open failed: {e}"),
        }
    }

    unsafe {
        let _ = MFShutdown();
        CoUninitialize();
    }
}

fn run_daemon() {
    unsafe {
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
        let power_watcher = PowerWatcher::register(ctrl_hwnd);
        let event_watcher = WinEventWatcher::install(ctrl_hwnd);

        let (ipc_tx, ipc_rx) = mpsc::channel();
        let telemetry = Arc::new(RwLock::new(DaemonTelemetry::default()));
        ipc::spawn_ipc_server(
            ipc_tx,
            Arc::clone(&telemetry),
            ctrl_hwnd.0 as isize,
            WM_IPC_WAKE,
        );

        let is_first_run = config.video_path.is_empty() && config.library.is_empty();
        let (topology, slots) = build_monitor_slots(&gpu, &config);

        let mut state = DaemonState {
            ctrl_hwnd,
            config,
            gpu,
            topology,
            slots,
            tray,
            power_watcher,
            _event_watcher: event_watcher,
            ipc_rx,
            telemetry,
            taskbar_created_msg,
            debounce_armed: false,
            hibernate_timer_armed: false,
        };
        state.evaluate_all_monitors();
        state.refresh_telemetry();

        DAEMON.with(|cell| {
            *cell.borrow_mut() = Some(state);
        });

        // First-run onboarding: automatically open visual settings when no wallpaper is configured yet.
        if is_first_run {
            launch_settings_process();
        }

        let _ = SetTimer(ctrl_hwnd, TIMER_TELEMETRY, 2000, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = KillTimer(ctrl_hwnd, TIMER_TELEMETRY);
        let _ = KillTimer(ctrl_hwnd, TIMER_OCCLUSION_DEBOUNCE);
        let _ = KillTimer(ctrl_hwnd, TIMER_HIBERNATE_CHECK);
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
                host,
                player,
                occluded_since: None,
            });
        }
    }

    (anchor.topology, slots)
}

impl DaemonState {
    fn schedule_occlusion_eval(&mut self) {
        if !self.debounce_armed {
            self.debounce_armed = true;
            unsafe {
                let _ = SetTimer(self.ctrl_hwnd, TIMER_OCCLUSION_DEBOUNCE, 150, None);
            }
        }
    }

    fn evaluate_all_monitors(&mut self) {
        let now = Instant::now();
        let descs: Vec<MonitorDescriptor> = self.slots.iter().map(|s| s.desc.clone()).collect();
        let mut ignore: Vec<HWND> = self.slots.iter().map(|s| s.host.hwnd).collect();
        ignore.push(self.ctrl_hwnd);

        let occlusions =
            compute_per_monitor_occlusion(&descs, self.config.occlusion_mode, &ignore);

        let mut any_waiting_hibernate = false;
        let power = self.power_watcher.state;

        for (i, slot) in self.slots.iter_mut().enumerate() {
            let occ = occlusions
                .get(i)
                .copied()
                .unwrap_or(monitor::occlusion::OcclusionResult {
                    occluded: false,
                    any_fullscreen: false,
                });

            if occ.occluded {
                if slot.occluded_since.is_none() {
                    slot.occluded_since = Some(now);
                }
            } else {
                slot.occluded_since = None;
            }

            let has_video = !self.config.video_for_monitor(&slot.desc.device_name).is_empty();
            let (desired, fps_cap) = evaluate_eco_state(
                &self.config,
                has_video,
                power,
                occ,
                slot.occluded_since,
                now,
            );

            if desired == PlaybackState::Paused
                && occ.occluded
                && self.config.hibernate_delay_secs > 0
                && !self.config.manual_paused
            {
                any_waiting_hibernate = true;
            }

            slot.player.set_state(desired, fps_cap);
        }

        // Only keep the 1s hibernate countdown timer alive when at least one monitor is waiting.
        if any_waiting_hibernate && !self.hibernate_timer_armed {
            self.hibernate_timer_armed = true;
            unsafe {
                let _ = SetTimer(self.ctrl_hwnd, TIMER_HIBERNATE_CHECK, 1000, None);
            }
        } else if !any_waiting_hibernate && self.hibernate_timer_armed {
            self.hibernate_timer_armed = false;
            unsafe {
                let _ = KillTimer(self.ctrl_hwnd, TIMER_HIBERNATE_CHECK);
            }
        }
    }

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
                self.evaluate_all_monitors();
                self.refresh_telemetry();
                return;
            }
        }

        for slot in &self.slots {
            let video = self
                .config
                .video_for_monitor(&slot.desc.device_name)
                .to_string();
            let state = if self.config.manual_paused {
                PlaybackState::Paused
            } else {
                PlaybackState::Active
            };
            slot.player.update(
                video,
                self.config.scale_mode,
                state,
                self.config.fps_cap,
                slot.desc.width() as u32,
                slot.desc.height() as u32,
            );
        }
        self.evaluate_all_monitors();
        self.refresh_telemetry();
    }

    fn rebuild_hosts(&mut self) {
        self.slots.clear();
        let (topology, slots) = build_monitor_slots(&self.gpu, &self.config);
        self.topology = topology;
        self.slots = slots;
        self.evaluate_all_monitors();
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
                    launch_settings_process();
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
            t.on_battery = self.power_watcher.state.on_battery;
            t.battery_saver = self.power_watcher.state.battery_saver;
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
                    launch_settings_process();
                }
                true
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                match id {
                    CMD_OPEN_SETTINGS => launch_settings_process(),
                    CMD_PICK_VIDEO => state.handle_pick_video(),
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
            WM_OCCLUSION_DIRTY => {
                state.schedule_occlusion_eval();
                true
            }
            WM_POWERBROADCAST | WM_WTSSESSION_CHANGE => {
                if state.power_watcher.handle_message(msg, wparam, lparam) {
                    state.evaluate_all_monitors();
                    state.refresh_telemetry();
                }
                true
            }
            WM_DISPLAYCHANGE => {
                state.rebuild_hosts();
                true
            }
            WM_TIMER => {
                match wparam.0 {
                    TIMER_OCCLUSION_DEBOUNCE => {
                        let _ = KillTimer(hwnd, TIMER_OCCLUSION_DEBOUNCE);
                        state.debounce_armed = false;
                        state.evaluate_all_monitors();
                        state.refresh_telemetry();
                    }
                    TIMER_HIBERNATE_CHECK => {
                        state.evaluate_all_monitors();
                        state.refresh_telemetry();
                    }
                    TIMER_TELEMETRY => {
                        state.refresh_telemetry();
                    }
                    _ => {}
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
