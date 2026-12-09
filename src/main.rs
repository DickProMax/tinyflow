#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod desktop;
mod i18n;
mod icon;
mod install;
mod ipc;
mod monitor;
mod player;
mod tray;
mod ui;

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MFSTARTUP_LITE, MF_VERSION};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, KillTimer, PostQuitMessage,
    RegisterClassExW, RegisterWindowMessageW, SetTimer, TranslateMessage, MSG, WM_APP, WM_COMMAND,
    WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_DWMCOMPOSITIONCHANGED, WM_ENDSESSION,
    WM_HOTKEY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_MBUTTONUP, WM_POWERBROADCAST, WM_RBUTTONUP,
    WM_SETTINGCHANGE, WM_TIMER, WM_WTSSESSION_CHANGE, WNDCLASSEXW, WS_OVERLAPPED,
};

use config::{
    AppConfig, MultiMonitorMode, PlaylistScheduler, PLAYLIST_ON_BOOT, PLAYLIST_ON_VIDEO_END,
};
use desktop::host::{probe_desktop_anchor, DesktopTopology, HostHealth, WallpaperHostWindow};
use desktop::static_wall::{
    capture_original_wallpaper, restore_original_wallpaper, sync_first_frames_async,
    StaticSyncTarget,
};
use desktop::{enumerate_monitors, MonitorDescriptor};
use ipc::{DaemonTelemetry, IpcCommand, MonitorStatusSnapshot};
use monitor::occlusion::{compute_per_monitor_occlusion, AppRules, OcclusionResult};
use monitor::power::{PowerEvent, PowerWatcher};
use monitor::{
    acknowledge_occlusion_dirty, evaluate_eco_state, WinEventWatcher, WM_OCCLUSION_DIRTY,
};
use player::gpu::GpuContext;
use player::worker::MonitorPlayer;
use player::{current_working_set_mb, set_eco_qos, PlaybackState};
use tray::{
    pick_video_file, TrayIcon, CMD_NEXT_WALL, CMD_OPEN_SETTINGS, CMD_PICK_VIDEO, CMD_QUIT,
    CMD_REATTACH, CMD_RECENT_BASE, CMD_RECENT_MAX, CMD_TOGGLE_PAUSE, CMD_TRIM_VRAM, WM_TRAY_ICON,
};

const CTRL_CLASS: PCWSTR = w!("TinyFlowControllerWindow");
const WM_IPC_WAKE: u32 = WM_APP + 20;
const WM_GPU_LOST: u32 = WM_APP + 21;
const WM_VIDEO_EOF: u32 = WM_APP + 22;

const TIMER_TELEMETRY: usize = 1;
const TIMER_OCCLUSION_DEBOUNCE: usize = 2;
const TIMER_HIBERNATE_CHECK: usize = 3;
const TIMER_RESUME_HEAL: usize = 4;
const TIMER_PLAYLIST: usize = 5;
const TIMER_DISPLAY_SYNC: usize = 6;
const TIMER_DISPLAY_SETTLE: usize = 7;
const TIMER_WAKE_HEAL_FAST: usize = 8;
const TIMER_WAKE_HEAL_SETTLE: usize = 9;
const TIMER_GPU_RETRY: usize = 10;

const HOTKEY_PAUSE_ID: i32 = 1;
const HOTKEY_NEXT_ID: i32 = 2;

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
    status_queried: Arc<AtomicBool>,
    telemetry_timer_active: Arc<AtomicBool>,
    last_telemetry_query: Option<Instant>,
    taskbar_created_msg: u32,
    debounce_armed: bool,
    hibernate_timer_armed: bool,
    playlist_timer_mins: u32,
    hotkeys_registered: bool,
    last_static_synced: String,
    last_gpu_recovery: Option<Instant>,
    playlist_scheduler: PlaylistScheduler,
    last_eof_advance: Option<Instant>,
    usage_checkpoint: Instant,
    usage_paused: bool,
}

/// Modal Win32 actions (`TrackPopupMenu`, `IFileOpenDialog::Show`) MUST run outside `DAEMON`'s
/// `RefCell` borrow because their nested message loops synchronously dispatch `WM_ENTERMENULOOP`,
/// `WM_INITMENUPOPUP`, `WM_TIMER`, `WM_IPC_WAKE`, etc. back into `ctrl_wnd_proc`.
enum DeferredDaemonTask {
    ShowTrayMenu {
        hwnd: HWND,
        lang: i18n::Lang,
        ui_theme: config::UiThemeStyle,
        is_paused: bool,
        library: Vec<String>,
        active_video: String,
    },
    PickVideo {
        hwnd: HWND,
        lang: i18n::Lang,
    },
}

thread_local! {
    static DAEMON: RefCell<Option<DaemonState>> = const { RefCell::new(None) };
    static DAEMON_PICKER_OPEN: Cell<bool> = const { Cell::new(false) };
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

    if let Some(pos) = args.iter().position(|a| a == "--optimize") {
        if let Some(path) = args.get(pos + 1) {
            let preset = args
                .get(pos + 2)
                .map(|s| config::ImportResolution::from_str(s))
                .unwrap_or_else(|| AppConfig::load().import_resolution);
            match player::transcode::transcode_to_mp4(path, preset) {
                Ok(out) => println!("OPTIMIZED: {}", out.display()),
                Err(e) => eprintln!("OPTIMIZE_ERR: {e}"),
            }
        }
        return;
    }

    if args.iter().any(|a| a == "--settings") {
        let auto_start_daemon = !args.iter().any(|a| a == "--from-daemon" || a == "--no-daemon");
        ui::run_settings_window(auto_start_daemon);
        return;
    }

    if let Some(pos) = args.iter().position(|a| a == "--self-test") {
        let video = args.get(pos + 1).map(|s| s.as_str()).unwrap_or("");
        run_self_test(video);
        return;
    }

    let silent = args.iter().any(|a| a == "--silent" || a == "--background");
    run_daemon(silent);
}

/// Spawns `tinyflow.exe --settings --from-daemon` as an isolated short-lived UI process so closing
/// the main window returns TinyFlow silently to the tray and reclaims 100% of UI memory via OS exit.
fn launch_settings_process() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe)
            .args(["--settings", "--from-daemon"])
            .spawn();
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
    println!("System Lang    : {:?}", i18n::detect_system_language());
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
                    "Video opened   : {}x{} @ {:.2} fps ({:?})",
                    dec.width, dec.height, dec.native_fps, dec.color_space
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
                            pres.set_dim_percent(&gpu, 20);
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

fn run_daemon(silent: bool) {
    unsafe {
        let mutex = CreateMutexW(None, true, w!("Local\\TinyFlow_Daemon_Mutex_v1"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if !silent {
                let _ = ipc::send_command("OPEN_SETTINGS");
            }
            if let Ok(h) = mutex {
                let _ = CloseHandle(h);
            }
            return;
        }

        let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        if MFStartup(MF_VERSION, MFSTARTUP_LITE).is_err() {
            if com_ok {
                CoUninitialize();
            }
            return;
        }

        let mut config = AppConfig::load();
        let is_first_run = config.video_path.is_empty() && config.library.is_empty();
        if config.seed_builtin_default_wallpaper() {
            let _ = config.save();
        }
        let mut playlist_scheduler = PlaylistScheduler::new();
        // Playlist "On Boot" rotation advances using the active video group & sequential/random order.
        if config.playlist_interval_mins == PLAYLIST_ON_BOOT {
            let pool = config.active_playlist_pool();
            if pool.len() > 1 {
                if let Some(next) =
                    playlist_scheduler.pick_next(&pool, &config.video_path, config.playlist_order)
                {
                    config.video_path = next;
                    let _ = config.save();
                }
            }
        }

        if config.eco_qos {
            set_eco_qos(true);
        }

        let Ok(gpu) = GpuContext::new(config.prefer_igpu) else {
            let _ = MFShutdown();
            if com_ok {
                CoUninitialize();
            }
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
            if com_ok {
                CoUninitialize();
            }
            return;
        };

        let taskbar_created_msg = RegisterWindowMessageW(w!("TaskbarCreated"));
        let lang = config.language.resolve();
        let tray = TrayIcon::new(ctrl_hwnd, lang);
        let power_watcher = PowerWatcher::register(ctrl_hwnd);
        let event_watcher = WinEventWatcher::install(ctrl_hwnd);

        let (ipc_tx, ipc_rx) = mpsc::channel();
        let telemetry = Arc::new(RwLock::new(DaemonTelemetry::default()));
        let status_queried = Arc::new(AtomicBool::new(false));
        let telemetry_timer_active = Arc::new(AtomicBool::new(false));
        ipc::spawn_ipc_server(
            ipc_tx,
            Arc::clone(&telemetry),
            Arc::clone(&status_queried),
            Arc::clone(&telemetry_timer_active),
            ctrl_hwnd.0 as isize,
            WM_IPC_WAKE,
        );

        let (topology, slots) = build_monitor_slots(&gpu, &config, ctrl_hwnd);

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
            status_queried,
            telemetry_timer_active,
            last_telemetry_query: None,
            taskbar_created_msg,
            debounce_armed: false,
            hibernate_timer_armed: false,
            playlist_timer_mins: 0,
            hotkeys_registered: false,
            last_static_synced: String::new(),
            last_gpu_recovery: None,
            playlist_scheduler,
            last_eof_advance: None,
            usage_checkpoint: Instant::now(),
            usage_paused: false,
        };
        state.sync_hotkeys();
        state.sync_playlist_timer();
        state.maybe_sync_static_wallpaper();
        state.evaluate_all_monitors();
        state.refresh_telemetry();

        DAEMON.with(|cell| {
            *cell.borrow_mut() = Some(state);
        });

        // Unified app UX: interactive launches always open the TinyFlow window right alongside
        // the wallpaper engine; `--silent` (Windows login autostart) stays quiet in the tray
        // unless this is a brand-new first run with no wallpaper configured yet.
        if !silent || is_first_run {
            launch_settings_process();
        }

        // Zero-idle-wakeup policy: TIMER_TELEMETRY is NOT armed unconditionally at startup;
        // it runs on-demand only while `--settings` actively queries `STATUS` via IPC.

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = KillTimer(ctrl_hwnd, TIMER_TELEMETRY);
        let _ = KillTimer(ctrl_hwnd, TIMER_OCCLUSION_DEBOUNCE);
        let _ = KillTimer(ctrl_hwnd, TIMER_HIBERNATE_CHECK);
        let _ = KillTimer(ctrl_hwnd, TIMER_RESUME_HEAL);
        let _ = KillTimer(ctrl_hwnd, TIMER_PLAYLIST);
        let _ = KillTimer(ctrl_hwnd, TIMER_DISPLAY_SYNC);
        let _ = KillTimer(ctrl_hwnd, TIMER_DISPLAY_SETTLE);
        let _ = KillTimer(ctrl_hwnd, TIMER_WAKE_HEAL_FAST);
        let _ = KillTimer(ctrl_hwnd, TIMER_WAKE_HEAL_SETTLE);
        let _ = KillTimer(ctrl_hwnd, TIMER_GPU_RETRY);
        DAEMON.with(|cell| {
            if let Some(mut st) = cell.borrow_mut().take() {
                st.flush_usage_time();
                st.unregister_hotkeys();
            }
        });

        let _ = MFShutdown();
        if com_ok {
            CoUninitialize();
        }
        if let Ok(h) = mutex {
            let _ = CloseHandle(h);
        }
    }
}

fn build_monitor_slots(
    gpu: &Arc<GpuContext>,
    config: &AppConfig,
    ctrl_hwnd: HWND,
) -> (DesktopTopology, Vec<MonitorSlot>) {
    let anchor = probe_desktop_anchor();
    let monitors = enumerate_monitors();
    let mut slots = Vec::with_capacity(monitors.len());

    let initial_state = if config.manual_paused {
        PlaybackState::Paused
    } else {
        PlaybackState::Active
    };

    let eof_enabled = config.playlist_interval_mins == PLAYLIST_ON_VIDEO_END
        && config.active_playlist_pool().len() > 1;

    for (idx, desc) in monitors.into_iter().enumerate() {
        if let Ok(host) = WallpaperHostWindow::create(&anchor, &desc) {
            let video = config
                .video_for_monitor(&desc.device_name)
                .to_string();
            let slot_eof = eof_enabled
                && (config.multi_monitor_mode == MultiMonitorMode::Independent || idx == 0);
            let player = MonitorPlayer::spawn(
                Arc::clone(gpu),
                host.hwnd,
                ctrl_hwnd,
                WM_GPU_LOST,
                WM_VIDEO_EOF,
                idx,
                desc.width() as u32,
                desc.height() as u32,
                video,
                config.scale_mode,
                config.dim_percent,
                initial_state,
                config.fps_cap,
                config.speed_percent,
                slot_eof,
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
    fn sync_hotkeys(&mut self) {
        if self.config.hotkeys_enabled && !self.hotkeys_registered {
            let mods = HOT_KEY_MODIFIERS(
                MOD_CONTROL.0 | MOD_ALT.0 | MOD_SHIFT.0 | MOD_NOREPEAT.0,
            );
            unsafe {
                let _ = RegisterHotKey(self.ctrl_hwnd, HOTKEY_PAUSE_ID, mods, 'P' as u32);
                let _ = RegisterHotKey(self.ctrl_hwnd, HOTKEY_NEXT_ID, mods, 'N' as u32);
            }
            self.hotkeys_registered = true;
        } else if !self.config.hotkeys_enabled && self.hotkeys_registered {
            self.unregister_hotkeys();
        }
    }

    fn unregister_hotkeys(&mut self) {
        if self.hotkeys_registered {
            unsafe {
                let _ = UnregisterHotKey(self.ctrl_hwnd, HOTKEY_PAUSE_ID);
                let _ = UnregisterHotKey(self.ctrl_hwnd, HOTKEY_NEXT_ID);
            }
            self.hotkeys_registered = false;
        }
    }

    fn sync_playlist_timer(&mut self) {
        let pool_len = self.config.active_playlist_pool().len();
        let desired = if self.config.playlist_interval_mins > PLAYLIST_ON_VIDEO_END
            && self.config.playlist_interval_mins < PLAYLIST_ON_BOOT
            && pool_len > 1
        {
            self.config.playlist_interval_mins
        } else {
            0
        };
        if desired != self.playlist_timer_mins {
            unsafe {
                let _ = KillTimer(self.ctrl_hwnd, TIMER_PLAYLIST);
                if desired > 0 {
                    let ms = desired.saturating_mul(60_000);
                    let _ = SetTimer(self.ctrl_hwnd, TIMER_PLAYLIST, ms, None);
                }
            }
            self.playlist_timer_mins = desired;
        }

        let eof_enabled =
            self.config.playlist_interval_mins == PLAYLIST_ON_VIDEO_END && pool_len > 1;
        for (idx, slot) in self.slots.iter().enumerate() {
            let slot_eof = eof_enabled
                && (self.config.multi_monitor_mode == MultiMonitorMode::Independent || idx == 0);
            slot.player.set_notify_eof(slot_eof);
        }
    }

    fn maybe_sync_static_wallpaper(&mut self) {
        if !self.config.sync_static_wallpaper {
            return;
        }
        let targets: Vec<StaticSyncTarget> =
            if self.config.multi_monitor_mode == MultiMonitorMode::Independent
                && !self.slots.is_empty()
            {
                self.slots
                    .iter()
                    .map(|s| {
                        let r = s.desc.rect;
                        StaticSyncTarget {
                            monitor_rect: Some((r.left, r.top, r.right, r.bottom)),
                            video_path: self
                                .config
                                .video_for_monitor(&s.desc.device_name)
                                .to_string(),
                        }
                    })
                    .filter(|t| !t.video_path.is_empty())
                    .collect()
            } else {
                let global = self.config.video_path.clone();
                if global.is_empty() {
                    Vec::new()
                } else {
                    vec![StaticSyncTarget {
                        monitor_rect: None,
                        video_path: global,
                    }]
                }
            };

        if targets.is_empty() {
            return;
        }

        let mut sig = format!(
            "{}|{}|",
            self.config.multi_monitor_mode.as_str(),
            self.config.scale_mode.as_str()
        );
        for t in &targets {
            sig.push_str(&format!("{:?}={};", t.monitor_rect, t.video_path));
        }

        if !self.last_static_synced.eq_ignore_ascii_case(&sig) {
            // Back up user's original Windows static wallpaper once before first overwrite.
            if self.config.original_static_wallpaper.is_empty() {
                if let Some((orig_path, orig_pos)) = capture_original_wallpaper() {
                    self.config.original_static_wallpaper = orig_path;
                    self.config.original_static_position = orig_pos;
                    let _ = self.config.save();
                }
            }
            self.last_static_synced = sig;
            sync_first_frames_async(targets, self.config.scale_mode, self.config.multi_monitor_mode);
        }
    }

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

        let rules = AppRules {
            force_hibernate: &self.config.force_hibernate_apps,
            ignore_occlusion: &self.config.ignore_occlusion_apps,
        };
        let occlusions = compute_per_monitor_occlusion(
            &descs,
            self.config.occlusion_mode,
            &ignore,
            &rules,
        );

        let mut any_waiting_hibernate = false;
        let power = self.power_watcher.state;

        for (i, slot) in self.slots.iter_mut().enumerate() {
            let occ = occlusions.get(i).copied().unwrap_or(OcclusionResult {
                occluded: false,
                any_fullscreen: false,
                force_hibernate: false,
            });

            if occ.occluded {
                if slot.occluded_since.is_none() {
                    slot.occluded_since = Some(now);
                }
            } else {
                slot.occluded_since = None;
            }

            let has_video = !self
                .config
                .video_for_monitor(&slot.desc.device_name)
                .is_empty();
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

    fn apply_config(&mut self, mut new_cfg: AppConfig) {
        let gpu_pref_changed = self.config.prefer_igpu != new_cfg.prefer_igpu;
        let eco_changed = self.config.eco_qos != new_cfg.eco_qos;
        let group_changed = self.config.groups != new_cfg.groups
            || self.config.active_group != new_cfg.active_group
            || self.config.playlist_order != new_cfg.playlist_order;
        let was_sync = self.config.sync_static_wallpaper;
        // Preserve backed-up original wallpaper if Settings wrote an older snapshot
        if new_cfg.original_static_wallpaper.is_empty()
            && !self.config.original_static_wallpaper.is_empty()
        {
            new_cfg.original_static_wallpaper = self.config.original_static_wallpaper.clone();
            new_cfg.original_static_position = self.config.original_static_position;
        }
        self.config = new_cfg;
        if group_changed {
            self.playlist_scheduler.reset();
        }

        if was_sync && !self.config.sync_static_wallpaper {
            self.last_static_synced.clear();
            restore_original_wallpaper(
                &self.config.original_static_wallpaper,
                self.config.original_static_position,
            );
        }

        if eco_changed {
            set_eco_qos(self.config.eco_qos);
        }
        self.sync_hotkeys();
        self.sync_playlist_timer();

        if gpu_pref_changed {
            self.recover_gpu_and_hosts();
            return;
        }

        for slot in &self.slots {
            let video = self
                .config
                .video_for_monitor(&slot.desc.device_name)
                .to_string();
            // Do NOT force `desired_state = Active` here before `evaluate_all_monitors()`,
            // otherwise changing theme/language while hibernated wakes sleeping decoders briefly!
            slot.player.update_config(
                video,
                self.config.scale_mode,
                self.config.dim_percent,
                self.config.fps_cap,
                self.config.speed_percent,
                slot.desc.width() as u32,
                slot.desc.height() as u32,
            );
        }
        self.maybe_sync_static_wallpaper();
        self.evaluate_all_monitors();
        self.refresh_telemetry();
    }

    fn rebuild_hosts(&mut self) {
        self.slots.clear();
        let (topology, slots) =
            build_monitor_slots(&self.gpu, &self.config, self.ctrl_hwnd);
        self.topology = topology;
        self.slots = slots;
        self.maybe_sync_static_wallpaper();
        self.evaluate_all_monitors();
        self.refresh_telemetry();
    }

    /// Schedules a two-stage display geometry sync (250ms fast + 850ms Progman-settle pass)
    /// so resolution, DPI scale, rotation, or taskbar changes adapt seamlessly without flicker.
    fn schedule_display_sync(&self) {
        unsafe {
            let _ = SetTimer(self.ctrl_hwnd, TIMER_DISPLAY_SYNC, 250, None);
            let _ = SetTimer(self.ctrl_hwnd, TIMER_DISPLAY_SETTLE, 850, None);
        }
    }

    /// Adapts wallpaper hosts & GPU swapchains IN-PLACE when resolution, DPI, or rotation changes
    /// on the same set of monitors (zero decoder restart!). Falls back to rebuild on hot-plug.
    fn sync_display_geometry(&mut self) {
        let anchor = probe_desktop_anchor();
        let monitors = enumerate_monitors();

        let same_topology = anchor.topology == self.topology;
        let same_monitors = monitors.len() == self.slots.len()
            && monitors
                .iter()
                .zip(self.slots.iter())
                .all(|(m, s)| m.device_name.eq_ignore_ascii_case(&s.desc.device_name));

        if !same_topology || !same_monitors {
            self.rebuild_hosts();
            return;
        }

        let mut any_changed = false;
        for (slot, new_desc) in self.slots.iter_mut().zip(monitors) {
            let geom_changed = slot.desc.rect.left != new_desc.rect.left
                || slot.desc.rect.top != new_desc.rect.top
                || slot.desc.rect.right != new_desc.rect.right
                || slot.desc.rect.bottom != new_desc.rect.bottom
                || slot.desc.work_rect.left != new_desc.work_rect.left
                || slot.desc.work_rect.top != new_desc.work_rect.top
                || slot.desc.work_rect.right != new_desc.work_rect.right
                || slot.desc.work_rect.bottom != new_desc.work_rect.bottom
                || slot.desc.dpi != new_desc.dpi;

            slot.host.reposition(&anchor, &new_desc);
            slot.desc = new_desc;
            if geom_changed {
                any_changed = true;
            }

            let video = self
                .config
                .video_for_monitor(&slot.desc.device_name)
                .to_string();
            slot.player.update_config(
                video,
                self.config.scale_mode,
                self.config.dim_percent,
                self.config.fps_cap,
                self.config.speed_percent,
                slot.desc.width() as u32,
                slot.desc.height() as u32,
            );
        }

        if any_changed {
            self.maybe_sync_static_wallpaper();
        }
        self.evaluate_all_monitors();
        self.refresh_telemetry();
    }

    /// Schedules two-stage non-destructive visual-stability healing after lid open, Modern
    /// Standby display wake, Windows Hello unlock, or DWM composition change.
    fn schedule_wake_heal(&self) {
        unsafe {
            let _ = SetTimer(self.ctrl_hwnd, TIMER_WAKE_HEAL_FAST, 350, None);
            let _ = SetTimer(self.ctrl_hwnd, TIMER_WAKE_HEAL_SETTLE, 1500, None);
        }
    }

    /// Checks GPU health, desktop topology, host Z-order, parent, and bounds.
    /// Repairs Z-order/position silently in-place (0 flash) or rebuilds only if truly detached.
    fn verify_and_heal_hosts(&mut self) {
        if self.gpu.is_device_lost() {
            self.recover_gpu_and_hosts();
            return;
        }

        let anchor = probe_desktop_anchor();
        let monitors = enumerate_monitors();

        let same_topology = anchor.topology == self.topology;
        let same_monitors = monitors.len() == self.slots.len()
            && monitors
                .iter()
                .zip(self.slots.iter())
                .all(|(m, s)| m.device_name.eq_ignore_ascii_case(&s.desc.device_name));

        if !same_topology || !same_monitors {
            self.rebuild_hosts();
            return;
        }

        let mut any_repaired = false;
        let mut any_geom_changed = false;
        for (slot, new_desc) in self.slots.iter_mut().zip(monitors) {
            match slot.host.verify_and_repair(&anchor, &new_desc) {
                HostHealth::NeedsRebuild => {
                    self.rebuild_hosts();
                    return;
                }
                HostHealth::RepairedInPlace => {
                    any_repaired = true;
                }
                HostHealth::Healthy => {}
            }

            let geom_changed = slot.desc.rect.left != new_desc.rect.left
                || slot.desc.rect.top != new_desc.rect.top
                || slot.desc.rect.right != new_desc.rect.right
                || slot.desc.rect.bottom != new_desc.rect.bottom
                || slot.desc.work_rect.left != new_desc.work_rect.left
                || slot.desc.work_rect.top != new_desc.work_rect.top
                || slot.desc.work_rect.right != new_desc.work_rect.right
                || slot.desc.work_rect.bottom != new_desc.work_rect.bottom
                || slot.desc.dpi != new_desc.dpi;
            if geom_changed {
                any_geom_changed = true;
                slot.desc = new_desc;
            }
        }

        if any_geom_changed {
            for slot in &self.slots {
                let video = self
                    .config
                    .video_for_monitor(&slot.desc.device_name)
                    .to_string();
                slot.player.update_config(
                    video,
                    self.config.scale_mode,
                    self.config.dim_percent,
                    self.config.fps_cap,
                    self.config.speed_percent,
                    slot.desc.width() as u32,
                    slot.desc.height() as u32,
                );
            }
            self.maybe_sync_static_wallpaper();
        }

        if any_repaired || any_geom_changed {
            self.evaluate_all_monitors();
            self.refresh_telemetry();
        } else {
            // Still ensure players aren't stuck hibernated after unlock/lid-open.
            self.evaluate_all_monitors();
        }
    }

    /// Full GPU device-lost / driver-reset recovery (rebuilds D3D11 + MF DXGI Manager + DComp + Hosts).
    /// Cooldown-guarded against multi-monitor error storms and auto-retries if driver is mid-reset.
    fn recover_gpu_and_hosts(&mut self) {
        let now = Instant::now();
        if let Some(prev) = self.last_gpu_recovery {
            if now.duration_since(prev) < std::time::Duration::from_millis(800) {
                return;
            }
        }
        self.last_gpu_recovery = Some(now);
        self.slots.clear();

        match GpuContext::new(self.config.prefer_igpu) {
            Ok(new_gpu) => {
                self.gpu = Arc::new(new_gpu);
                let (topology, slots) =
                    build_monitor_slots(&self.gpu, &self.config, self.ctrl_hwnd);
                self.topology = topology;
                self.slots = slots;
                self.maybe_sync_static_wallpaper();
                self.evaluate_all_monitors();
                self.refresh_telemetry();
            }
            Err(_) => {
                // Display driver is still resetting (e.g. mid-TDR or slow wake) -> retry in 1.5s.
                unsafe {
                    let _ = SetTimer(self.ctrl_hwnd, TIMER_GPU_RETRY, 1500, None);
                }
            }
        }
    }

    fn live_usage_seconds(&self) -> u64 {
        if self.usage_paused {
            self.config.usage_seconds
        } else {
            self.config
                .usage_seconds
                .saturating_add(self.usage_checkpoint.elapsed().as_secs())
        }
    }

    fn sync_usage_into_config(&mut self) -> u64 {
        if self.usage_paused {
            return 0;
        }
        let elapsed = self.usage_checkpoint.elapsed().as_secs();
        if elapsed > 0 {
            self.config.usage_seconds = self.config.usage_seconds.saturating_add(elapsed);
            self.usage_checkpoint = Instant::now();
        }
        elapsed
    }

    /// Flushes accumulated active usage seconds to `config.ini` without using idle wakeup timers.
    fn flush_usage_time(&mut self) {
        if self.sync_usage_into_config() > 0 {
            let _ = self.config.save();
        }
    }

    fn switch_global_video(&mut self, path: String) {
        self.sync_usage_into_config();
        self.config.video_path = path.clone();
        self.config.add_to_library(&path);
        self.config.manual_paused = false;
        let _ = self.config.save();
        let cfg = self.config.clone();
        self.apply_config(cfg);
    }

    fn next_wallpaper(&mut self, manual: bool) {
        let pool = if manual {
            self.config.manual_next_pool()
        } else {
            self.config.active_playlist_pool()
        };
        if pool.len() <= 1 {
            if let Some(only) = pool.first() {
                if !self.config.video_path.eq_ignore_ascii_case(only) {
                    self.switch_global_video(only.clone());
                }
            }
            return;
        }
        let cur = self.config.video_path.clone();
        if let Some(next) =
            self.playlist_scheduler
                .pick_next(&pool, &cur, self.config.playlist_order)
        {
            self.switch_global_video(next);
        }
    }

    /// Advances the active wallpaper video group when a clip reaches EOF in `播完切换` mode.
    fn handle_video_eof(&mut self, monitor_idx: usize) {
        if self.config.playlist_interval_mins != PLAYLIST_ON_VIDEO_END || self.config.manual_paused
        {
            return;
        }
        let now = Instant::now();
        if let Some(prev) = self.last_eof_advance {
            if now.duration_since(prev) < std::time::Duration::from_millis(1200) {
                return;
            }
        }
        let pool = self.config.active_playlist_pool();
        if pool.len() <= 1 {
            return;
        }
        self.last_eof_advance = Some(now);

        if self.config.multi_monitor_mode == MultiMonitorMode::Independent {
            if let Some(slot) = self.slots.get(monitor_idx) {
                let dev = slot.desc.device_name.clone();
                let cur = self.config.video_for_monitor(&dev).to_string();
                if let Some(next) =
                    self.playlist_scheduler
                        .pick_next(&pool, &cur, self.config.playlist_order)
                {
                    self.sync_usage_into_config();
                    self.config.set_monitor_video(&dev, next);
                    let _ = self.config.save();
                    let cfg = self.config.clone();
                    self.apply_config(cfg);
                    return;
                }
            }
        }
        self.next_wallpaper(false);
    }

    fn toggle_pause(&mut self) {
        self.sync_usage_into_config();
        self.config.manual_paused = !self.config.manual_paused;
        let _ = self.config.save();
        let cfg = self.config.clone();
        self.apply_config(cfg);
    }

    /// Returns true if any display is actively visible & playing (so auto-playlist rotation
    /// does not fire mid-game, during lock/sleep, or while all monitors are hibernated).
    fn should_advance_scheduled_playlist(&self) -> bool {
        let p = self.power_watcher.state;
        if self.config.manual_paused
            || p.display_off
            || p.session_locked
            || p.remote_session
            || p.system_suspended
        {
            return false;
        }
        self.slots.iter().any(|slot| {
            matches!(
                slot.player.snapshot().state,
                PlaybackState::Active | PlaybackState::EcoThrottled
            )
        })
    }

    /// Trims DXGI/D3D11 driver caches safely: uses `trim_caches()` when any monitor is actively
    /// rendering (avoids `ClearState()` on shared multi-monitor context) and full `trim_vram()` when idle.
    fn trim_gpu_safe(&self) {
        let any_active = self.slots.iter().any(|slot| {
            matches!(
                slot.player.snapshot().state,
                PlaybackState::Active | PlaybackState::EcoThrottled
            )
        });
        if any_active {
            self.gpu.trim_caches();
        } else {
            self.gpu.trim_vram();
        }
    }

    fn ensure_telemetry_timer(&mut self) {
        self.last_telemetry_query = Some(Instant::now());
        if !self.telemetry_timer_active.swap(true, Ordering::AcqRel) {
            unsafe {
                let _ = SetTimer(self.ctrl_hwnd, TIMER_TELEMETRY, 2000, None);
            }
        }
    }

    fn maybe_disarm_telemetry_timer(&mut self) {
        if self.status_queried.swap(false, Ordering::AcqRel) {
            self.last_telemetry_query = Some(Instant::now());
            return;
        }
        let stale = self
            .last_telemetry_query
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(8));
        if stale && self.telemetry_timer_active.swap(false, Ordering::AcqRel) {
            unsafe {
                let _ = KillTimer(self.ctrl_hwnd, TIMER_TELEMETRY);
            }
        }
    }

    fn drain_ipc(&mut self) {
        if self.status_queried.swap(false, Ordering::AcqRel) {
            self.ensure_telemetry_timer();
            self.refresh_telemetry();
        }
        let mut quit = false;
        while let Ok(cmd) = self.ipc_rx.try_recv() {
            match cmd {
                IpcCommand::ReloadConfig => {
                    let live_usage = self.live_usage_seconds();
                    self.usage_checkpoint = Instant::now();
                    let mut cfg = AppConfig::load();
                    cfg.usage_seconds = cfg.usage_seconds.max(live_usage);
                    self.apply_config(cfg);
                }
                IpcCommand::OpenSettings => {
                    self.flush_usage_time();
                    launch_settings_process();
                }
                IpcCommand::TogglePause => self.toggle_pause(),
                IpcCommand::NextWallpaper => self.next_wallpaper(true),
                IpcCommand::ReattachDesktop => self.rebuild_hosts(),
                IpcCommand::TrimVram => {
                    self.trim_gpu_safe();
                    self.refresh_telemetry();
                }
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
        let lang = self.config.language.resolve();
        let trs = i18n::tr(lang);
        // State-only tray tooltip (no jittering MB/FPS) so `TrayIcon::set_tooltip` sends zero
        // redundant cross-process `Shell_NotifyIconW(NIM_MODIFY)` wakeups to `explorer.exe`.
        let tip = if self.config.manual_paused {
            format!("TinyFlow — {}", trs.btn_pause)
        } else if let Some(first) = mons.first() {
            let st_label = if first.state == "Hibernated" {
                trs.state_sleeping
            } else {
                first.state.as_str()
            };
            format!("TinyFlow — {}", st_label)
        } else {
            trs.tray_tip_default.to_string()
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
            t.usage_seconds = self.live_usage_seconds();
            t.monitors = mons;
        }
    }
}

fn run_deferred_daemon_task(task: DeferredDaemonTask) {
    match task {
        DeferredDaemonTask::ShowTrayMenu {
            hwnd,
            lang,
            ui_theme,
            is_paused,
            library,
            active_video,
        } => {
            ui::tray_menu::show_themed_tray_menu(
                hwnd,
                lang,
                ui_theme,
                is_paused,
                &library,
                &active_video,
            );
        }
        DeferredDaemonTask::PickVideo { hwnd, lang } => {
            let already_open = DAEMON_PICKER_OPEN.with(|flag| {
                if flag.get() {
                    true
                } else {
                    flag.set(true);
                    false
                }
            });
            if already_open {
                return;
            }
            struct PickerResetGuard;
            impl Drop for PickerResetGuard {
                fn drop(&mut self) {
                    DAEMON_PICKER_OPEN.with(|flag| flag.set(false));
                }
            }
            let _guard = PickerResetGuard;

            if let Some(path) = pick_video_file(hwnd, lang) {
                if crate::player::transcode::needs_mp4_conversion(&path) {
                    // Always convert imported non-MP4 resources at Original resolution by default.
                    std::thread::spawn(move || {
                        if let Ok(out) = crate::player::transcode::transcode_to_mp4(
                            &path,
                            config::ImportResolution::Original,
                        ) {
                            let out_str = out.to_string_lossy().to_string();
                            let mut cfg = AppConfig::load();
                            cfg.video_path = out_str.clone();
                            cfg.add_to_library(&out_str);
                            cfg.manual_paused = false;
                            let _ = cfg.save();
                            let _ = ipc::send_command("RELOAD");
                        }
                    });
                } else {
                    DAEMON.with(|cell| {
                        if let Ok(mut borrow) = cell.try_borrow_mut() {
                            if let Some(state) = borrow.as_mut() {
                                state.switch_global_video(path);
                            }
                        }
                    });
                }
            }
        }
    }
}

unsafe extern "system" fn ctrl_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let (handled, deferred) = DAEMON.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            return (false, None);
        };
        let Some(state) = borrow.as_mut() else {
            return (false, None);
        };

        if msg == state.taskbar_created_msg && state.taskbar_created_msg != 0 {
            let lang = state.config.language.resolve();
            state.tray.re_add(lang);
            state.rebuild_hosts();
            // Explorer's Progman/SHELLDLL_DefView may finish initializing slightly after TaskbarCreated.
            let _ = SetTimer(hwnd, TIMER_WAKE_HEAL_SETTLE, 1200, None);
            return (true, None);
        }

        let mut deferred_task = None;
        let handled = match msg {
            WM_TRAY_ICON => {
                let ev = (lparam.0 & 0xFFFF) as u32;
                if ev == WM_RBUTTONUP {
                    let lang = state.config.language.resolve();
                    let active_video = state.config.video_path.clone();
                    deferred_task = Some(DeferredDaemonTask::ShowTrayMenu {
                        hwnd: state.ctrl_hwnd,
                        lang,
                        ui_theme: state.config.ui_theme,
                        is_paused: state.config.manual_paused,
                        library: state.config.library.clone(),
                        active_video,
                    });
                } else if ev == WM_MBUTTONUP {
                    state.toggle_pause();
                } else if ev == WM_LBUTTONDBLCLK || ev == WM_LBUTTONUP {
                    state.flush_usage_time();
                    launch_settings_process();
                }
                true
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                if (CMD_RECENT_BASE..CMD_RECENT_BASE + CMD_RECENT_MAX).contains(&id) {
                    let idx = id - CMD_RECENT_BASE;
                    if let Some(path) = state.config.library.get(idx).cloned() {
                        state.switch_global_video(path);
                    }
                    return (true, None);
                }
                match id {
                    CMD_OPEN_SETTINGS => {
                        state.flush_usage_time();
                        launch_settings_process();
                    }
                    CMD_PICK_VIDEO => {
                        deferred_task = Some(DeferredDaemonTask::PickVideo {
                            hwnd: state.ctrl_hwnd,
                            lang: state.config.language.resolve(),
                        });
                    }
                    CMD_NEXT_WALL => state.next_wallpaper(true),
                    CMD_TOGGLE_PAUSE => state.toggle_pause(),
                    CMD_REATTACH => state.rebuild_hosts(),
                    CMD_TRIM_VRAM => {
                        state.trim_gpu_safe();
                        state.refresh_telemetry();
                    }
                    CMD_QUIT => PostQuitMessage(0),
                    _ => {}
                }
                true
            }
            WM_HOTKEY => {
                match wparam.0 as i32 {
                    HOTKEY_PAUSE_ID => state.toggle_pause(),
                    HOTKEY_NEXT_ID => state.next_wallpaper(true),
                    _ => {}
                }
                true
            }
            WM_IPC_WAKE => {
                state.drain_ipc();
                true
            }
            WM_GPU_LOST => {
                state.recover_gpu_and_hosts();
                true
            }
            WM_VIDEO_EOF => {
                state.handle_video_eof(wparam.0);
                true
            }
            WM_OCCLUSION_DIRTY => {
                acknowledge_occlusion_dirty();
                state.schedule_occlusion_eval();
                true
            }
            WM_SETTINGCHANGE => {
                // Only sync display geometry on taskbar work-area (SPI_SETWORKAREA = 0x002F)
                // or DPI override changes (0x009F). Ignore SPI_SETDESKWALLPAPER (0x0014) to
                // avoid self-triggered feedback loops when syncing frame 0 static wallpaper!
                const SPI_SETWORKAREA_ID: usize = 0x002F;
                const SPI_SETLOGICALDPIOVERRIDE_ID: usize = 0x009F;
                if wparam.0 == SPI_SETWORKAREA_ID || wparam.0 == SPI_SETLOGICALDPIOVERRIDE_ID {
                    state.schedule_display_sync();
                }
                true
            }
            WM_DPICHANGED | WM_DISPLAYCHANGE => {
                state.schedule_display_sync();
                true
            }
            WM_DWMCOMPOSITIONCHANGED => {
                state.schedule_wake_heal();
                true
            }
            WM_POWERBROADCAST | WM_WTSSESSION_CHANGE => {
                match state.power_watcher.handle_message(msg, wparam, lparam) {
                    PowerEvent::SystemSuspend => {
                        state.flush_usage_time();
                        state.usage_paused = true;
                        state.evaluate_all_monitors();
                        state.gpu.trim_vram();
                        state.refresh_telemetry();
                    }
                    PowerEvent::SystemResume => {
                        state.usage_checkpoint = Instant::now();
                        state.usage_paused = false;
                        // Two-stage wake heal: fast check at 900ms + dock/Explorer settle at 2200ms.
                        let _ = SetTimer(hwnd, TIMER_RESUME_HEAL, 900, None);
                        let _ = SetTimer(hwnd, TIMER_WAKE_HEAL_SETTLE, 2200, None);
                    }
                    PowerEvent::WakeHeal => {
                        // Lid opened, Modern Standby display turned on, or Windows Hello unlocked:
                        // immediately resume playback cleanly, then verify Z-order/GPU at 350ms & 1500ms.
                        state.evaluate_all_monitors();
                        state.schedule_wake_heal();
                        state.refresh_telemetry();
                    }
                    PowerEvent::StateChanged => {
                        state.evaluate_all_monitors();
                        if state.power_watcher.state.display_off
                            || state.power_watcher.state.session_locked
                        {
                            state.gpu.trim_vram();
                        }
                        state.refresh_telemetry();
                    }
                    PowerEvent::None => {}
                }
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
                    TIMER_RESUME_HEAL => {
                        let _ = KillTimer(hwnd, TIMER_RESUME_HEAL);
                        state.verify_and_heal_hosts();
                    }
                    TIMER_WAKE_HEAL_FAST => {
                        let _ = KillTimer(hwnd, TIMER_WAKE_HEAL_FAST);
                        state.verify_and_heal_hosts();
                    }
                    TIMER_WAKE_HEAL_SETTLE => {
                        let _ = KillTimer(hwnd, TIMER_WAKE_HEAL_SETTLE);
                        state.verify_and_heal_hosts();
                    }
                    TIMER_GPU_RETRY => {
                        let _ = KillTimer(hwnd, TIMER_GPU_RETRY);
                        state.last_gpu_recovery = None;
                        state.recover_gpu_and_hosts();
                    }
                    TIMER_DISPLAY_SYNC => {
                        let _ = KillTimer(hwnd, TIMER_DISPLAY_SYNC);
                        state.sync_display_geometry();
                    }
                    TIMER_DISPLAY_SETTLE => {
                        let _ = KillTimer(hwnd, TIMER_DISPLAY_SETTLE);
                        state.sync_display_geometry();
                    }
                    TIMER_PLAYLIST => {
                        if state.should_advance_scheduled_playlist() {
                            state.next_wallpaper(false);
                        }
                    }
                    TIMER_TELEMETRY => {
                        state.refresh_telemetry();
                        state.maybe_disarm_telemetry_timer();
                    }
                    _ => {}
                }
                true
            }
            WM_ENDSESSION => {
                if wparam.0 != 0 {
                    state.flush_usage_time();
                }
                false
            }
            WM_DESTROY => {
                state.flush_usage_time();
                PostQuitMessage(0);
                true
            }
            _ => false,
        };
        (handled, deferred_task)
    });

    if let Some(task) = deferred {
        run_deferred_daemon_task(task);
    }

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
    fn ctrl_wnd_proc_reentrant_borrow_does_not_panic() {
        // Simulate a nested Win32 callback (such as WM_ENTERMENULOOP / WM_TIMER while
        // TrackPopupMenu or IFileOpenDialog::Show runs) arriving while DAEMON is borrowed.
        DAEMON.with(|cell| {
            let _held = cell.borrow_mut();
            unsafe {
                let _ = ctrl_wnd_proc(
                    HWND::default(),
                    WM_TIMER,
                    WPARAM(TIMER_TELEMETRY),
                    LPARAM(0),
                );
                // WM_ENTERMENULOOP = 0x0211
                let _ = ctrl_wnd_proc(HWND::default(), 0x0211, WPARAM(1), LPARAM(0));
            }
        });
    }
}
