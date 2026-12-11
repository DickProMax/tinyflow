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
    GetLastInputInfo, RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, LASTINPUTINFO, MOD_ALT,
    MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, KillTimer, PostQuitMessage,
    RegisterClassExW, RegisterWindowMessageW, SetCoalescableTimer, SetTimer, TranslateMessage, MSG,
    WM_APP, WM_COMMAND, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_DWMCOMPOSITIONCHANGED,
    WM_ENDSESSION, WM_HOTKEY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_MBUTTONUP, WM_POWERBROADCAST,
    WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER, WM_WTSSESSION_CHANGE, WNDCLASSEXW, WS_OVERLAPPED,
};

use config::{AppConfig, BatteryPolicy, PlaylistScheduler, PLAYLIST_ON_BOOT, PLAYLIST_ON_VIDEO_END};
use desktop::host::{probe_desktop_anchor, DesktopTopology, HostHealth, WallpaperHostWindow};
use desktop::screensaver::ScreensaverWindow;
use desktop::static_wall::{
    capture_original_wallpaper, restore_original_wallpaper, sync_first_frame_async,
};
use desktop::{primary_monitor, MonitorDescriptor};
use ipc::{DaemonTelemetry, IpcCommand, MonitorStatusSnapshot};
use monitor::occlusion::{compute_primary_occlusion, AppRules};
use monitor::power::{PowerEvent, PowerWatcher};
use monitor::{
    acknowledge_occlusion_dirty, evaluate_eco_state, WinEventWatcher, WM_OCCLUSION_DIRTY,
};
use player::gpu::GpuContext;
use player::worker::MonitorPlayer;
use player::{current_working_set_mb, set_eco_qos, set_low_memory_priority, PlaybackState};
use tray::{
    pick_video_file, TrayIcon, CMD_NEXT_WALL, CMD_OPEN_SETTINGS, CMD_PICK_VIDEO, CMD_QUIT,
    CMD_REATTACH, CMD_RECENT_BASE, CMD_RECENT_MAX, CMD_SCREENSAVER, CMD_TOGGLE_PAUSE,
    CMD_TRIM_VRAM, WM_TRAY_ICON,
};

const CTRL_CLASS: PCWSTR = w!("TinyFlowControllerWindow");
const WM_IPC_WAKE: u32 = WM_APP + 20;
const WM_GPU_LOST: u32 = WM_APP + 21;
const WM_VIDEO_EOF: u32 = WM_APP + 22;
const WM_SS_DISMISS: u32 = WM_APP + 23;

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
const TIMER_DEEP_SLEEP: usize = 11;
const TIMER_ACTIVE_FS_GUARD: usize = 12;
const TIMER_BOOT_SETTLE: usize = 13;
const TIMER_SCREENSAVER_IDLE: usize = 14;
const TIMER_SS_FADE_DONE: usize = 15;

#[link(name = "kernel32")]
extern "system" {
    fn GetTickCount() -> u32;
}

const HOTKEY_PAUSE_ID: i32 = 1;
const HOTKEY_NEXT_ID: i32 = 2;

struct PrimarySlot {
    desc: MonitorDescriptor,
    host: WallpaperHostWindow,
    player: MonitorPlayer,
}

struct DaemonState {
    ctrl_hwnd: HWND,
    config: AppConfig,
    gpu: Option<Arc<GpuContext>>,
    mf_started: bool,
    last_adapter_name: String,
    last_is_low_power_gpu: bool,
    last_primary_desc: Option<MonitorDescriptor>,
    occluded_since: Option<Instant>,
    topology: DesktopTopology,
    slot: Option<PrimarySlot>,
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
    deep_sleep_timer_armed: bool,
    active_fs_guard_armed: bool,
    playlist_timer_mins: u32,
    hotkeys_registered: bool,
    last_static_synced: String,
    last_gpu_recovery: Option<Instant>,
    playlist_scheduler: PlaylistScheduler,
    last_eof_advance: Option<Instant>,
    usage_checkpoint: Instant,
    usage_paused: bool,
    boot_settle_step: u8,
    effective_eco_qos: bool,
    screensaver: Option<ScreensaverWindow>,
    screensaver_active: bool,
    screensaver_idle_timer_armed: bool,
    screensaver_cooldown_until: Option<Instant>,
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

    if let Some(pos) = args.iter().position(|a| a == "--pack-trailer") {
        let Some(mp4) = args.get(pos + 1) else {
            eprintln!("Usage: tinyflow --pack-trailer <default_2k.mp4> <out.exe>");
            std::process::exit(2);
        };
        let Some(out) = args.get(pos + 2) else {
            eprintln!("Usage: tinyflow --pack-trailer <default_2k.mp4> <out.exe>");
            std::process::exit(2);
        };
        let exe = std::env::current_exe().expect("current_exe");
        match config::pack_exe_with_trailer(&exe, std::path::Path::new(mp4), std::path::Path::new(out)) {
            Ok(bytes) => println!("PACKED_TRAILER: {} ({} bytes)", out, bytes),
            Err(e) => {
                eprintln!("PACK_TRAILER_ERR: {e}");
                std::process::exit(1);
            }
        }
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
    let mem_prio_ok = set_low_memory_priority();
    let anchor = probe_desktop_anchor();
    let primary = primary_monitor();
    println!("=== TinyFlow Self-Test ===");
    println!("System Lang    : {:?}", i18n::detect_system_language());
    println!("EcoQoS / LowMem: eco={eco_ok}, low_mem_prio={mem_prio_ok}");
    println!("Desktop topo   : {}", anchor.topology.label());
    if let Some(ref m) = primary {
        println!(
            "Primary display: {} {}x{} dpi={}",
            m.device_name,
            m.width(),
            m.height(),
            m.dpi
        );
    }

    let gpu = match GpuContext::new_for_display(true, primary.as_ref().map(|m| m.rect)) {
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
        "GPU Adapter    : {} (low_power={}, d3d11va={}, hdr_display={})",
        gpu.adapter_name,
        gpu.is_low_power_gpu,
        gpu.has_video_support,
        gpu.is_hdr_display()
    );
    println!(
        "Idle Memory    : RAM {:.1} MB | VRAM {:.1} MB",
        current_working_set_mb(),
        gpu.current_vram_mb()
    );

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
                            let mut dpb_slices = 0u32;
                            let mut dpb_bind = 0u32;
                            let mut last_sample = None;
                            for i in 0..75 {
                                if let Ok(Some(frame)) = dec.read_next_frame(&gpu) {
                                    if dpb_slices == 0 {
                                        let mut td = windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC::default();
                                        frame.texture.GetDesc(&mut td);
                                        dpb_slices = td.ArraySize;
                                        dpb_bind = td.BindFlags;
                                    }
                                    if frame.is_hw_decode {
                                        hw_frames += 1;
                                    } else {
                                        sw_frames += 1;
                                    }
                                    let _ = pres.present(&gpu, &frame);
                                    if i == 14 {
                                        println!(
                                            "Cold-Open Peak : RAM {:.1} MB | VRAM {:.1} MB (DPB ArraySize={}, bind=0x{:X})",
                                            current_working_set_mb(),
                                            gpu.current_vram_mb(),
                                            dpb_slices,
                                            dpb_bind
                                        );
                                        player::trim_working_set();
                                    }
                                    if i == 74 {
                                        last_sample = Some(frame);
                                    }
                                }
                            }
                            println!("Decoded frames : hw={hw_frames}, sw={sw_frames}");
                            println!("Render path    : {}", pres.active_path().label());
                            if let Some(ref reason) = pres.last_mpo_fallback_reason {
                                println!("MPO fallback   : {reason}");
                            }
                            println!(
                                "Steady Active  : RAM {:.1} MB | VRAM {:.1} MB",
                                current_working_set_mb(),
                                gpu.current_vram_mb()
                            );
                            // Simulate Pause Freeze-Frame Decoder Eviction (screen holds frame, decoder dropped)
                            pres.detach_dpb_for_pause_freeze(&gpu, last_sample.as_ref());
                            drop(last_sample);
                            drop(dec);
                            // Wait briefly for the tight-loop's async GPU CopySubresourceRegion fence
                            // to retire (in live playback this happens 1.2s after the last frame).
                            gpu.trim_vram();
                            std::thread::sleep(Duration::from_millis(60));
                            gpu.trim_vram();
                            println!(
                                "Paused (Frozen): RAM {:.1} MB | VRAM {:.1} MB",
                                current_working_set_mb(),
                                gpu.current_vram_mb()
                            );
                            // Simulate Full Hibernate (all surfaces released, GpuContext kept alive)
                            pres.release_surfaces(&gpu);
                            gpu.trim_vram();
                            println!(
                                "Hibernated     : RAM {:.1} MB | VRAM {:.1} MB",
                                current_working_set_mb(),
                                gpu.current_vram_mb()
                            );
                            // Simulate Zero-VRAM Deep Sleep (destroy DComp + D3D11Device + MFShutdown)
                            drop(pres);
                        }
                        let _ = DestroyWindow(hwnd);
                    }
                }
            }
            Err(e) => eprintln!("VideoDecoder::open failed: {e}"),
        }
    }

    drop(gpu);
    unsafe {
        let _ = MFShutdown();
    }
    player::trim_working_set();
    println!(
        "Deep Sleep (0V): RAM {:.1} MB | VRAM {:.1} MB",
        current_working_set_mb(),
        player::gpu::query_process_vram_without_device_mb()
    );

    unsafe {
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
        // Automatically upgrade existing autostart users from delayed HKCU\Run to the zero-UAC
        // instant-logon Task Scheduler entry (`\TinyFlowAutostart`) so reboots launch within ~1-2s.
        if config.autostart
            && config::is_autostart_enabled()
            && !config::has_fast_autostart_task()
        {
            let _ = config::set_autostart_enabled(true);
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

        set_low_memory_priority();
        if config.eco_qos {
            set_eco_qos(true);
        }

        let primary_rc = primary_monitor().map(|m| m.rect);
        let Ok(gpu) = GpuContext::new_for_display(config.prefer_igpu, primary_rc) else {
            let _ = MFShutdown();
            if com_ok {
                CoUninitialize();
            }
            return;
        };
        let last_adapter_name = gpu.adapter_name.clone();
        let last_is_low_power_gpu = gpu.is_low_power_gpu;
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

        let init_state = if config.manual_paused {
            PlaybackState::Paused
        } else {
            PlaybackState::Active
        };
        let (topology, slot) = build_primary_slot(&gpu, &config, ctrl_hwnd, init_state, config.fps_cap);
        let last_primary_desc = slot.as_ref().map(|s| s.desc.clone()).or_else(primary_monitor);

        let initial_eco_qos = config.eco_qos;
        let mut state = DaemonState {
            ctrl_hwnd,
            config,
            gpu: Some(gpu),
            mf_started: true,
            last_adapter_name,
            last_is_low_power_gpu,
            last_primary_desc,
            occluded_since: None,
            topology,
            slot,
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
            deep_sleep_timer_armed: false,
            active_fs_guard_armed: false,
            playlist_timer_mins: 0,
            hotkeys_registered: false,
            last_static_synced: String::new(),
            last_gpu_recovery: None,
            playlist_scheduler,
            last_eof_advance: None,
            usage_checkpoint: Instant::now(),
            usage_paused: false,
            boot_settle_step: 0,
            effective_eco_qos: initial_eco_qos,
            screensaver: None,
            screensaver_active: false,
            screensaver_idle_timer_armed: false,
            screensaver_cooldown_until: None,
        };
        let need_boot_settle = silent || !state.tray.is_added();
        state.sync_hotkeys();
        state.sync_playlist_timer();
        state.sync_screensaver_idle_timer();
        state.maybe_sync_static_wallpaper();
        state.evaluate_primary_monitor();
        state.refresh_telemetry();

        DAEMON.with(|cell| {
            *cell.borrow_mut() = Some(state);
        });

        // During fast Windows logon autostart (`--silent`), Explorer's taskbar notification area
        // and Win11 24H2 RaisedDesktop/WorkerW hierarchy may finish initializing a few seconds
        // after TinyFlow starts. Arm a bounded 3-shot settle heal (1.5s, 5s, 12s) that guarantees
        // the tray icon is registered and the wallpaper host stays strictly above WorkerW.
        if need_boot_settle {
            let _ = SetTimer(ctrl_hwnd, TIMER_BOOT_SETTLE, 1500, None);
        }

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
        let _ = KillTimer(ctrl_hwnd, TIMER_DEEP_SLEEP);
        let _ = KillTimer(ctrl_hwnd, TIMER_ACTIVE_FS_GUARD);
        let _ = KillTimer(ctrl_hwnd, TIMER_BOOT_SETTLE);
        let _ = KillTimer(ctrl_hwnd, TIMER_SCREENSAVER_IDLE);
        let _ = KillTimer(ctrl_hwnd, TIMER_SS_FADE_DONE);
        let mut need_mf_shutdown = false;
        DAEMON.with(|cell| {
            if let Some(mut st) = cell.borrow_mut().take() {
                st.flush_usage_time();
                st.unregister_hotkeys();
                st.screensaver = None;
                st.slot = None;
                st.gpu = None;
                need_mf_shutdown = st.mf_started;
            }
        });

        if need_mf_shutdown {
            let _ = MFShutdown();
        }
        if com_ok {
            CoUninitialize();
        }
        if let Ok(h) = mutex {
            let _ = CloseHandle(h);
        }
    }
}

fn build_primary_slot(
    gpu: &Arc<GpuContext>,
    config: &AppConfig,
    ctrl_hwnd: HWND,
    initial_state: PlaybackState,
    initial_fps_cap: u32,
) -> (DesktopTopology, Option<PrimarySlot>) {
    let anchor = probe_desktop_anchor();
    let Some(desc) = primary_monitor() else {
        return (anchor.topology, None);
    };

    let eof_enabled = config.playlist_interval_mins == PLAYLIST_ON_VIDEO_END
        && config.active_playlist_pool().len() > 1;

    let slot = WallpaperHostWindow::create(&anchor, &desc)
        .ok()
        .map(|host| {
            let player = MonitorPlayer::spawn(
                Arc::clone(gpu),
                host.hwnd,
                ctrl_hwnd,
                WM_GPU_LOST,
                WM_VIDEO_EOF,
                desc.width() as u32,
                desc.height() as u32,
                config.video_path.clone(),
                config.scale_mode,
                config.active_cover_offset_x(),
                config.dim_percent,
                initial_state,
                initial_fps_cap,
                config.speed_percent,
                eof_enabled,
            );
            PrimarySlot { desc, host, player }
        });

    (anchor.topology, slot)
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
        if let Some(ref slot) = self.slot {
            slot.player.set_notify_eof(eof_enabled);
        }
    }

    fn maybe_sync_static_wallpaper(&mut self) {
        if !self.config.sync_static_wallpaper || self.config.video_path.is_empty() {
            return;
        }
        let active_offset = self.config.active_cover_offset_x();
        let sig = format!(
            "{}|{}|{}",
            self.config.scale_mode.as_str(),
            active_offset,
            self.config.video_path
        );
        if !self.last_static_synced.eq_ignore_ascii_case(&sig) {
            if self.config.original_static_wallpaper.is_empty() {
                if let Some((orig_path, orig_pos)) = capture_original_wallpaper() {
                    self.config.original_static_wallpaper = orig_path;
                    self.config.original_static_position = orig_pos;
                    let _ = self.config.save();
                }
            }
            self.last_static_synced = sig;
            sync_first_frame_async(
                self.config.video_path.clone(),
                self.config.scale_mode,
                active_offset,
            );
        }
    }

    fn schedule_occlusion_eval(&mut self) {
        if !self.debounce_armed {
            self.debounce_armed = true;
            // Fast 50ms reaction when waking back from occlusion/sleep for snappy desktop handoff;
            // 150ms debounce when active to ignore transient focus changes without flicker.
            let delay_ms = if self.occluded_since.is_some() || self.slot.is_none() {
                50
            } else {
                150
            };
            unsafe {
                let _ = SetTimer(self.ctrl_hwnd, TIMER_OCCLUSION_DEBOUNCE, delay_ms, None);
            }
        }
    }

    fn ensure_mf_started(&mut self) -> bool {
        if self.mf_started {
            return true;
        }
        let ok = unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok() };
        if ok {
            self.mf_started = true;
        }
        ok
    }

    fn disarm_deep_sleep_timer(&mut self) {
        if self.deep_sleep_timer_armed {
            self.deep_sleep_timer_armed = false;
            unsafe {
                let _ = KillTimer(self.ctrl_hwnd, TIMER_DEEP_SLEEP);
            }
        }
    }

    fn arm_deep_sleep_timer(&mut self, delay_ms: u32) {
        if !self.deep_sleep_timer_armed && (self.gpu.is_some() || self.slot.is_some()) {
            self.deep_sleep_timer_armed = true;
            unsafe {
                let _ = SetTimer(self.ctrl_hwnd, TIMER_DEEP_SLEEP, delay_ms, None);
            }
        }
    }

    fn sync_active_fs_guard(&mut self, should_guard: bool) {
        if should_guard && !self.active_fs_guard_armed {
            self.active_fs_guard_armed = true;
            unsafe {
                // Coalescable 2s timer with 500ms kernel slack: catches keyboard-only F11 /
                // Win+Up / Win+Down geometry changes (both enter & exit) without waking CPU
                // cores out of C-states, and is completely disarmed on lock/display-off/pause.
                if SetCoalescableTimer(self.ctrl_hwnd, TIMER_ACTIVE_FS_GUARD, 2000, None, 500) == 0
                {
                    let _ = SetTimer(self.ctrl_hwnd, TIMER_ACTIVE_FS_GUARD, 2000, None);
                }
            }
        } else if !should_guard && self.active_fs_guard_armed {
            self.active_fs_guard_armed = false;
            unsafe {
                let _ = KillTimer(self.ctrl_hwnd, TIMER_ACTIVE_FS_GUARD);
            }
        }
    }

    /// Re-verifies whether the primary monitor is still dormant right when `TIMER_DEEP_SLEEP`
    /// fires, preventing a spurious GPU teardown if the user Alt-Tabbed back to desktop right
    /// before the 150ms occlusion debounce settled.
    fn maybe_enter_deep_sleep(&mut self) {
        self.disarm_deep_sleep_timer();
        let now = Instant::now();
        let power = self.power_watcher.state;
        let has_video = !self.config.video_path.is_empty();
        let desc = self
            .slot
            .as_ref()
            .map(|s| s.desc.clone())
            .or_else(|| self.last_primary_desc.clone())
            .or_else(primary_monitor);

        if let Some(primary_desc) = desc {
            let ignore: [HWND; 3] = [
                self.slot
                    .as_ref()
                    .map(|s| s.host.hwnd)
                    .unwrap_or_default(),
                self.screensaver_hwnd(),
                self.ctrl_hwnd,
            ];
            let rules = AppRules {
                force_hibernate: &self.config.force_hibernate_apps,
                ignore_occlusion: &self.config.ignore_occlusion_apps,
            };
            let occ = compute_primary_occlusion(
                &primary_desc,
                self.config.occlusion_mode,
                &ignore,
                &rules,
            );
            let (desired, _) = evaluate_eco_state(
                &self.config,
                has_video,
                power,
                occ,
                self.occluded_since,
                now,
            );
            if !matches!(desired, PlaybackState::Hibernated | PlaybackState::NoVideo) {
                self.evaluate_primary_monitor();
                self.refresh_telemetry();
                return;
            }
        }
        self.enter_deep_sleep();
    }

    fn occlusion_guard_needed(&self) -> bool {
        let power = self.power_watcher.state;
        !self.config.video_path.is_empty()
            && !self.config.manual_paused
            && !power.display_off
            && !power.session_locked
            && !power.system_suspended
            && !power.remote_session
            && !(power.battery_saver && self.config.pause_on_battery_saver)
            && !(power.on_battery && self.config.battery_policy == BatteryPolicy::Pause)
    }

    fn screensaver_hwnd(&self) -> HWND {
        self.screensaver
            .as_ref()
            .map(|s| s.hwnd)
            .unwrap_or_default()
    }

    fn sync_effective_eco_qos(&mut self) {
        // If an over-spec video (e.g. >4096px wide H.264) silently falls back to CPU software
        // decoding inside Media Foundation, temporarily lift process-wide EcoQoS during active
        // playback so MF's internal software worker threads aren't throttled onto E-cores.
        let sw_active = self.slot.as_ref().is_some_and(|s| {
            let snap = s.player.snapshot();
            matches!(
                snap.state,
                PlaybackState::Active | PlaybackState::EcoThrottled
            ) && snap.video_w > 0
                && !snap.hw_decode
        });
        let want_eco = self.config.eco_qos && !sw_active;
        if self.effective_eco_qos != want_eco {
            self.effective_eco_qos = want_eco;
            set_eco_qos(want_eco);
        }
    }

    fn sync_screensaver_idle_timer(&mut self) {
        let power = self.power_watcher.state;
        let should_arm = self.config.screensaver_idle_mins > 0
            && !self.config.video_path.is_empty()
            && !self.config.manual_paused
            && !power.display_off
            && !power.session_locked
            && !power.system_suspended
            && !power.remote_session;
        if should_arm && !self.screensaver_idle_timer_armed {
            self.screensaver_idle_timer_armed = true;
            unsafe {
                if SetCoalescableTimer(self.ctrl_hwnd, TIMER_SCREENSAVER_IDLE, 2000, None, 500) == 0
                {
                    let _ = SetTimer(self.ctrl_hwnd, TIMER_SCREENSAVER_IDLE, 2000, None);
                }
            }
        } else if !should_arm && self.screensaver_idle_timer_armed {
            self.screensaver_idle_timer_armed = false;
            unsafe {
                let _ = KillTimer(self.ctrl_hwnd, TIMER_SCREENSAVER_IDLE);
            }
        }
    }

    fn start_screensaver(&mut self) {
        if self.screensaver_active || self.config.video_path.is_empty() {
            return;
        }
        let power = self.power_watcher.state;
        if power.display_off || power.session_locked || power.system_suspended || power.remote_session
        {
            return;
        }
        unsafe {
            let _ = KillTimer(self.ctrl_hwnd, TIMER_SS_FADE_DONE);
        }
        self.screensaver = None;
        self.disarm_deep_sleep_timer();
        if self.gpu.is_none() || self.slot.is_none() {
            if !self.wake_from_deep_sleep(PlaybackState::Active, self.config.fps_cap) {
                return;
            }
        }
        let Some(ref slot) = self.slot else {
            return;
        };
        let desc = slot.desc.clone();
        if let Ok(ss) = ScreensaverWindow::create(&desc, self.ctrl_hwnd, WM_SS_DISMISS) {
            slot.player.set_screensaver_hwnd(Some(ss.hwnd));
            slot.player
                .set_state(PlaybackState::Active, self.config.fps_cap);
            self.screensaver = Some(ss);
            self.screensaver_active = true;
            self.refresh_telemetry();
        }
    }

    fn exit_screensaver(&mut self) {
        if !self.screensaver_active && self.screensaver.is_none() {
            return;
        }
        self.screensaver_active = false;
        self.screensaver_cooldown_until = Some(Instant::now() + Duration::from_secs(3));
        if let Some(ref ss) = self.screensaver {
            ss.begin_click_through_exit();
        }
        if let Some(ref slot) = self.slot {
            slot.player.begin_screensaver_fade_out();
        }
        unsafe {
            let _ = SetTimer(self.ctrl_hwnd, TIMER_SS_FADE_DONE, 340, None);
        }
        self.evaluate_primary_monitor();
        self.refresh_telemetry();
    }

    fn finish_exit_screensaver(&mut self) {
        unsafe {
            let _ = KillTimer(self.ctrl_hwnd, TIMER_SS_FADE_DONE);
        }
        if let Some(ref slot) = self.slot {
            slot.player.set_screensaver_hwnd(None);
        }
        self.screensaver = None;
    }

    fn check_idle_screensaver(&mut self) {
        if self.screensaver_active || self.config.screensaver_idle_mins == 0 {
            return;
        }
        if self
            .screensaver_cooldown_until
            .is_some_and(|until| Instant::now() < until)
        {
            return;
        }
        let power = self.power_watcher.state;
        let battery_blocked = (power.battery_saver && self.config.pause_on_battery_saver)
            || (power.on_battery && self.config.battery_policy == BatteryPolicy::Pause);
        let idle_ms = query_user_idle_ms();
        let blocked_by_app = self
            .slot
            .as_ref()
            .map(|s| s.desc.clone())
            .or_else(|| self.last_primary_desc.clone())
            .or_else(primary_monitor)
            .is_some_and(|desc| {
                let ignore: [HWND; 3] = [
                    self.slot
                        .as_ref()
                        .map(|s| s.host.hwnd)
                        .unwrap_or_default(),
                    self.screensaver_hwnd(),
                    self.ctrl_hwnd,
                ];
                let rules = AppRules {
                    force_hibernate: &self.config.force_hibernate_apps,
                    ignore_occlusion: &self.config.ignore_occlusion_apps,
                };
                let occ = compute_primary_occlusion(
                    &desc,
                    self.config.occlusion_mode,
                    &ignore,
                    &rules,
                );
                occ.any_fullscreen || occ.force_hibernate
            });

        if should_trigger_idle_screensaver(
            idle_ms,
            self.config.screensaver_idle_mins,
            !self.config.video_path.is_empty(),
            self.config.manual_paused,
            power.display_off || power.session_locked || power.system_suspended || power.remote_session,
            battery_blocked || blocked_by_app,
        ) {
            self.start_screensaver();
        }
    }

    /// True Zero-VRAM Deep Sleep: tears down `MonitorPlayer`, `WallpaperHostWindow`, `IDCompositionDevice`,
    /// `ID3D11Device`, and `MFShutdown()` so 3A games / AI / lock-screen see literally `0.0 MB` VRAM
    /// (reclaiming even the 14-65 MB D3D11 driver context overhead on iGPU/RTX dGPUs!).
    fn enter_deep_sleep(&mut self) {
        self.finish_exit_screensaver();
        self.screensaver_active = false;
        self.disarm_deep_sleep_timer();
        let keep_guard = self.occlusion_guard_needed();
        self.sync_active_fs_guard(keep_guard);
        if self.slot.is_none() && self.gpu.is_none() {
            return;
        }
        if let Some(ref s) = self.slot {
            self.last_primary_desc = Some(s.desc.clone());
        }
        self.slot = None;
        self.gpu = None;
        if self.mf_started {
            unsafe {
                let _ = MFShutdown();
            }
            self.mf_started = false;
        }
        self.sync_effective_eco_qos();
        player::trim_working_set();
        self.refresh_telemetry();
    }

    /// Seamlessly rebuilds `MFStartup` + display-affinity `GpuContext` + primary host window when
    /// waking from Zero-VRAM Deep Sleep back to a visible desktop (~50 ms + snappy 140 ms DWM fade-in).
    fn wake_from_deep_sleep(&mut self, desired: PlaybackState, fps_cap: u32) -> bool {
        self.disarm_deep_sleep_timer();
        // Temporarily lift EcoQoS during cold GPU/DComp/MF wake so battery-mode E-core throttling
        // never delays desktop transition; `sync_effective_eco_qos()` re-arms right after wake.
        if self.effective_eco_qos {
            self.effective_eco_qos = false;
            set_eco_qos(false);
        }
        if !self.ensure_mf_started() {
            self.sync_effective_eco_qos();
            return false;
        }
        let primary_rc = primary_monitor()
            .or_else(|| self.last_primary_desc.clone())
            .map(|m| m.rect);
        let gpu = if let Some(ref existing) = self.gpu {
            Arc::clone(existing)
        } else {
            match GpuContext::new_for_display(self.config.prefer_igpu, primary_rc) {
                Ok(new_gpu) => {
                    self.last_adapter_name = new_gpu.adapter_name.clone();
                    self.last_is_low_power_gpu = new_gpu.is_low_power_gpu;
                    let arc = Arc::new(new_gpu);
                    self.gpu = Some(Arc::clone(&arc));
                    arc
                }
                Err(_) => {
                    self.sync_effective_eco_qos();
                    unsafe {
                        let _ = SetTimer(self.ctrl_hwnd, TIMER_GPU_RETRY, 1500, None);
                    }
                    return false;
                }
            }
        };

        let (topology, slot) =
            build_primary_slot(&gpu, &self.config, self.ctrl_hwnd, desired, fps_cap);
        self.topology = topology;
        if let Some(ref s) = slot {
            self.last_primary_desc = Some(s.desc.clone());
        }
        self.slot = slot;
        self.sync_effective_eco_qos();
        true
    }

    fn evaluate_primary_monitor(&mut self) {
        let now = Instant::now();
        let power = self.power_watcher.state;
        let mut waiting_hibernate = false;

        let desc = self
            .slot
            .as_ref()
            .map(|s| s.desc.clone())
            .or_else(|| self.last_primary_desc.clone())
            .or_else(primary_monitor);

        let Some(primary_desc) = desc else {
            self.sync_active_fs_guard(false);
            return;
        };
        self.last_primary_desc = Some(primary_desc.clone());

        let ignore: [HWND; 3] = [
            self.slot
                .as_ref()
                .map(|s| s.host.hwnd)
                .unwrap_or_default(),
            self.screensaver_hwnd(),
            self.ctrl_hwnd,
        ];
        let rules = AppRules {
            force_hibernate: &self.config.force_hibernate_apps,
            ignore_occlusion: &self.config.ignore_occlusion_apps,
        };
        let occ = compute_primary_occlusion(
            &primary_desc,
            self.config.occlusion_mode,
            &ignore,
            &rules,
        );

        if occ.occluded {
            if self.occluded_since.is_none() {
                self.occluded_since = Some(now);
            }
        } else {
            self.occluded_since = None;
        }

        let has_video = !self.config.video_path.is_empty();
        let (desired, fps_cap) = evaluate_eco_state(
            &self.config,
            has_video,
            power,
            occ,
            self.occluded_since,
            now,
        );

        if desired == PlaybackState::Paused
            && occ.occluded
            && self.config.hibernate_delay_secs > 0
            && !self.config.manual_paused
        {
            waiting_hibernate = true;
        }

        if self.screensaver_active {
            // While the macOS-style seamless screensaver is visible, keep the shared timeline
            // active unless a fullscreen game, blacklisted app, lock, or display-off interrupts.
            let interrupt = occ.any_fullscreen
                || occ.force_hibernate
                || power.display_off
                || power.session_locked
                || power.system_suspended
                || power.remote_session
                || !has_video;
            if interrupt {
                self.exit_screensaver();
            } else {
                self.disarm_deep_sleep_timer();
                if let Some(ref slot) = self.slot {
                    slot.player
                        .set_state(PlaybackState::Active, self.config.fps_cap);
                }
                self.sync_effective_eco_qos();
                self.sync_screensaver_idle_timer();
                return;
            }
        }

        let is_dormant = matches!(desired, PlaybackState::Hibernated | PlaybackState::NoVideo);
        if is_dormant {
            if let Some(ref slot) = self.slot {
                slot.player.set_state(desired, fps_cap);
            }
            if self.gpu.is_some() || self.slot.is_some() {
                // Fast 1.2s teardown for fullscreen games / blacklisted apps / lock / display-off,
                // 2.5s when exceeding the 256 MB footprint budget, or 30s warm retention under 256 MB
                // so frequent desktop switches remain instantaneous without cold GPU rebuilds.
                let urgent = occ.any_fullscreen
                    || occ.force_hibernate
                    || power.display_off
                    || power.session_locked
                    || power.system_suspended;
                let footprint_mb = current_working_set_mb()
                    + self.gpu.as_ref().map(|g| g.current_vram_mb()).unwrap_or(0.0);
                let delay_ms = player::choose_deep_sleep_delay_ms(urgent, footprint_mb);
                self.arm_deep_sleep_timer(delay_ms);
            }
        } else {
            self.disarm_deep_sleep_timer();
            if self.gpu.is_none() || self.slot.is_none() {
                let _ = self.wake_from_deep_sleep(desired, fps_cap);
            } else if let Some(ref slot) = self.slot {
                slot.player.set_state(desired, fps_cap);
            }
        }

        // Keep the coalesced 2s geometry guard armed ONLY while the desktop session is live and
        // eligible to transition via keyboard-only F11 / Win+Up / Win+Down; completely disarmed
        // (0 timers) during lock-screen, display-off, sleep, RDP, manual pause, or battery pause.
        let guard_needed = self.occlusion_guard_needed();
        self.sync_active_fs_guard(guard_needed);
        self.sync_screensaver_idle_timer();
        self.sync_effective_eco_qos();

        if waiting_hibernate && !self.hibernate_timer_armed {
            self.hibernate_timer_armed = true;
            unsafe {
                let _ = SetTimer(self.ctrl_hwnd, TIMER_HIBERNATE_CHECK, 1000, None);
            }
        } else if !waiting_hibernate && self.hibernate_timer_armed {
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
            self.sync_effective_eco_qos();
        }
        self.sync_hotkeys();
        self.sync_playlist_timer();
        self.sync_screensaver_idle_timer();

        if gpu_pref_changed && self.gpu.is_some() {
            self.recover_gpu_and_hosts();
            return;
        }

        if let Some(ref slot) = self.slot {
            slot.player.update_config(
                self.config.video_path.clone(),
                self.config.scale_mode,
                self.config.active_cover_offset_x(),
                self.config.dim_percent,
                self.config.fps_cap,
                self.config.speed_percent,
                slot.desc.width() as u32,
                slot.desc.height() as u32,
            );
        }
        self.maybe_sync_static_wallpaper();
        self.evaluate_primary_monitor();
        self.refresh_telemetry();
    }

    fn rebuild_hosts(&mut self) {
        self.finish_exit_screensaver();
        self.screensaver_active = false;
        self.slot = None;
        if let Some(ref gpu) = self.gpu {
            let init_state = if self.config.manual_paused {
                PlaybackState::Paused
            } else {
                PlaybackState::Active
            };
            let (topology, slot) =
                build_primary_slot(gpu, &self.config, self.ctrl_hwnd, init_state, self.config.fps_cap);
            self.topology = topology;
            if let Some(ref s) = slot {
                self.last_primary_desc = Some(s.desc.clone());
            }
            self.slot = slot;
        }
        self.maybe_sync_static_wallpaper();
        self.evaluate_primary_monitor();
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

    /// Adapts primary wallpaper host & GPU swapchain IN-PLACE when resolution, DPI, or rotation
    /// changes on the same primary display (zero decoder restart!). If the primary display switched
    /// to a different physical monitor (e.g. external 4K monitor wired to dGPU), re-binds display-affinity GPU!
    fn sync_display_geometry(&mut self) {
        let anchor = probe_desktop_anchor();
        let Some(new_desc) = primary_monitor() else {
            return;
        };
        let Some(ref gpu) = self.gpu else {
            // Currently in Zero-VRAM Deep Sleep: update cached descriptor without waking GPU!
            self.last_primary_desc = Some(new_desc);
            self.topology = anchor.topology;
            self.evaluate_primary_monitor();
            self.refresh_telemetry();
            return;
        };
        gpu.refresh_hdr_status(Some(new_desc.rect));

        let same_topology = anchor.topology == self.topology;
        let same_primary_device = self
            .slot
            .as_ref()
            .is_some_and(|s| s.desc.device_name.eq_ignore_ascii_case(&new_desc.device_name));

        if !same_primary_device {
            self.last_gpu_recovery = None;
            self.recover_gpu_and_hosts();
            return;
        }

        if !same_topology {
            self.rebuild_hosts();
            return;
        }

        let mut geom_changed = false;
        if let Some(ref mut slot) = self.slot {
            geom_changed = slot.desc.rect.left != new_desc.rect.left
                || slot.desc.rect.top != new_desc.rect.top
                || slot.desc.rect.right != new_desc.rect.right
                || slot.desc.rect.bottom != new_desc.rect.bottom
                || slot.desc.work_rect.left != new_desc.work_rect.left
                || slot.desc.work_rect.top != new_desc.work_rect.top
                || slot.desc.work_rect.right != new_desc.work_rect.right
                || slot.desc.work_rect.bottom != new_desc.work_rect.bottom
                || slot.desc.dpi != new_desc.dpi;

            slot.host.reposition(&anchor, &new_desc);
            slot.desc = new_desc.clone();
            self.last_primary_desc = Some(new_desc);
            slot.player.update_config(
                self.config.video_path.clone(),
                self.config.scale_mode,
                self.config.active_cover_offset_x(),
                self.config.dim_percent,
                self.config.fps_cap,
                self.config.speed_percent,
                slot.desc.width() as u32,
                slot.desc.height() as u32,
            );
        }

        if geom_changed {
            self.maybe_sync_static_wallpaper();
        }
        self.evaluate_primary_monitor();
        self.refresh_telemetry();
    }

    fn schedule_wake_heal(&self) {
        unsafe {
            let _ = SetTimer(self.ctrl_hwnd, TIMER_WAKE_HEAL_FAST, 350, None);
            let _ = SetTimer(self.ctrl_hwnd, TIMER_WAKE_HEAL_SETTLE, 1500, None);
        }
    }

    fn verify_and_heal_hosts(&mut self) {
        if let Some(ref gpu) = self.gpu {
            if gpu.is_device_lost() {
                self.recover_gpu_and_hosts();
                return;
            }
        } else {
            // In Zero-VRAM Deep Sleep: evaluate whether desktop is visible now (wakes automatically if so).
            self.evaluate_primary_monitor();
            self.refresh_telemetry();
            return;
        }

        let anchor = probe_desktop_anchor();
        let Some(new_desc) = primary_monitor() else {
            return;
        };
        if let Some(ref gpu) = self.gpu {
            gpu.refresh_hdr_status(Some(new_desc.rect));
        }

        let same_topology = anchor.topology == self.topology;
        let same_primary_device = self
            .slot
            .as_ref()
            .is_some_and(|s| s.desc.device_name.eq_ignore_ascii_case(&new_desc.device_name));

        if !same_primary_device {
            self.last_gpu_recovery = None;
            self.recover_gpu_and_hosts();
            return;
        }

        if !same_topology {
            self.rebuild_hosts();
            return;
        }

        let mut repaired = false;
        let mut geom_changed = false;
        if let Some(ref mut slot) = self.slot {
            match slot.host.verify_and_repair(&anchor, &new_desc) {
                HostHealth::NeedsRebuild => {
                    self.rebuild_hosts();
                    return;
                }
                HostHealth::RepairedInPlace => {
                    repaired = true;
                }
                HostHealth::Healthy => {}
            }

            geom_changed = slot.desc.rect.left != new_desc.rect.left
                || slot.desc.rect.top != new_desc.rect.top
                || slot.desc.rect.right != new_desc.rect.right
                || slot.desc.rect.bottom != new_desc.rect.bottom
                || slot.desc.work_rect.left != new_desc.work_rect.left
                || slot.desc.work_rect.top != new_desc.work_rect.top
                || slot.desc.work_rect.right != new_desc.work_rect.right
                || slot.desc.work_rect.bottom != new_desc.work_rect.bottom
                || slot.desc.dpi != new_desc.dpi;
            if geom_changed {
                slot.desc = new_desc.clone();
                self.last_primary_desc = Some(new_desc);
                slot.player.update_config(
                    self.config.video_path.clone(),
                    self.config.scale_mode,
                    self.config.active_cover_offset_x(),
                    self.config.dim_percent,
                    self.config.fps_cap,
                    self.config.speed_percent,
                    slot.desc.width() as u32,
                    slot.desc.height() as u32,
                );
            }
        }

        if geom_changed {
            self.maybe_sync_static_wallpaper();
        }
        self.evaluate_primary_monitor();
        if repaired || geom_changed {
            self.refresh_telemetry();
        }
    }

    fn recover_gpu_and_hosts(&mut self) {
        let now = Instant::now();
        if let Some(prev) = self.last_gpu_recovery {
            if now.duration_since(prev) < std::time::Duration::from_millis(800) {
                return;
            }
        }
        self.last_gpu_recovery = Some(now);
        self.finish_exit_screensaver();
        self.screensaver_active = false;
        self.disarm_deep_sleep_timer();
        self.slot = None;
        self.gpu = None;

        if !self.ensure_mf_started() {
            unsafe {
                let _ = SetTimer(self.ctrl_hwnd, TIMER_GPU_RETRY, 1500, None);
            }
            return;
        }

        let primary_rc = primary_monitor().map(|m| m.rect);
        match GpuContext::new_for_display(self.config.prefer_igpu, primary_rc) {
            Ok(new_gpu) => {
                self.last_adapter_name = new_gpu.adapter_name.clone();
                self.last_is_low_power_gpu = new_gpu.is_low_power_gpu;
                let gpu_arc = Arc::new(new_gpu);
                let init_state = if self.config.manual_paused {
                    PlaybackState::Paused
                } else {
                    PlaybackState::Active
                };
                let (topology, slot) = build_primary_slot(
                    &gpu_arc,
                    &self.config,
                    self.ctrl_hwnd,
                    init_state,
                    self.config.fps_cap,
                );
                self.gpu = Some(gpu_arc);
                self.topology = topology;
                if let Some(ref s) = slot {
                    self.last_primary_desc = Some(s.desc.clone());
                }
                self.slot = slot;
                self.maybe_sync_static_wallpaper();
                self.evaluate_primary_monitor();
                self.refresh_telemetry();
            }
            Err(_) => {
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

    fn handle_video_eof(&mut self) {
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
        if self.config.active_playlist_pool().len() <= 1 {
            return;
        }
        self.last_eof_advance = Some(now);
        self.next_wallpaper(false);
    }

    fn toggle_pause(&mut self) {
        self.sync_usage_into_config();
        self.config.manual_paused = !self.config.manual_paused;
        let _ = self.config.save();
        let cfg = self.config.clone();
        self.apply_config(cfg);
    }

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
        self.slot.as_ref().is_some_and(|slot| {
            matches!(
                slot.player.snapshot().state,
                PlaybackState::Active | PlaybackState::EcoThrottled
            )
        })
    }

    fn trim_gpu_safe(&self) {
        let Some(ref gpu) = self.gpu else {
            player::trim_working_set();
            return;
        };
        let active = self.slot.as_ref().is_some_and(|slot| {
            matches!(
                slot.player.snapshot().state,
                PlaybackState::Active | PlaybackState::EcoThrottled
            )
        });
        if active {
            gpu.trim_caches();
        } else {
            gpu.trim_vram();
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
                IpcCommand::PreviewScreensaver => self.start_screensaver(),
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
        self.sync_effective_eco_qos();
        let primary_snap = if let Some(ref slot) = self.slot {
            let snap = slot.player.snapshot();
            Some(MonitorStatusSnapshot {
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
            })
        } else {
            self.last_primary_desc.as_ref().map(|desc| MonitorStatusSnapshot {
                device_name: desc.device_name.clone(),
                width: desc.width(),
                height: desc.height(),
                state: if self.config.video_path.is_empty() {
                    "NoVideo".to_string()
                } else {
                    "Hibernated".to_string()
                },
                render_path: "Deep Sleep (0 MB VRAM)".to_string(),
                hw_decode: false,
                fps: 0.0,
                video_w: 0,
                video_h: 0,
                video_path: self.config.video_path.clone(),
            })
        };

        let mem_mb = current_working_set_mb();
        let vram_mb = self
            .gpu
            .as_ref()
            .map(|g| g.current_vram_mb())
            .unwrap_or(0.0);
        let lang = self.config.language.resolve();
        let trs = i18n::tr(lang);
        let tip = if self.config.manual_paused {
            format!("TinyFlow — {}", trs.btn_pause)
        } else if let Some(ref mon) = primary_snap {
            let st_label = if mon.state == "Hibernated" {
                trs.state_sleeping
            } else {
                mon.state.as_str()
            };
            format!("TinyFlow — {}", st_label)
        } else {
            trs.tray_tip_default.to_string()
        };
        self.tray.set_tooltip(&tip);

        if let Ok(mut t) = self.telemetry.write() {
            t.topology = self.topology.label().to_string();
            t.adapter_name = self
                .gpu
                .as_ref()
                .map(|g| g.adapter_name.clone())
                .unwrap_or_else(|| self.last_adapter_name.clone());
            t.is_low_power_gpu = self
                .gpu
                .as_ref()
                .map(|g| g.is_low_power_gpu)
                .unwrap_or(self.last_is_low_power_gpu);
            t.on_battery = self.power_watcher.state.on_battery;
            t.battery_saver = self.power_watcher.state.battery_saver;
            t.eco_qos_active = self.config.eco_qos;
            t.manual_paused = self.config.manual_paused;
            t.working_set_mb = mem_mb;
            t.vram_mb = vram_mb;
            t.usage_seconds = self.live_usage_seconds();
            t.primary = primary_snap;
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
                    let families = crate::player::transcode::fold_library_families(
                        &state.config.library,
                        &state.config.video_path,
                    );
                    if let Some(fam) = families.get(idx) {
                        state.switch_global_video(fam.active_path.clone());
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
                    CMD_SCREENSAVER => state.start_screensaver(),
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
                state.handle_video_eof();
                true
            }
            WM_SS_DISMISS => {
                state.exit_screensaver();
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
                        state.enter_deep_sleep();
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
                        state.evaluate_primary_monitor();
                        state.schedule_wake_heal();
                        state.refresh_telemetry();
                    }
                    PowerEvent::StateChanged => {
                        if state.power_watcher.state.display_off
                            || state.power_watcher.state.session_locked
                        {
                            state.enter_deep_sleep();
                        } else {
                            state.evaluate_primary_monitor();
                            state.refresh_telemetry();
                        }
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
                        state.evaluate_primary_monitor();
                        state.refresh_telemetry();
                    }
                    TIMER_HIBERNATE_CHECK => {
                        state.evaluate_primary_monitor();
                        state.refresh_telemetry();
                    }
                    TIMER_DEEP_SLEEP => {
                        state.maybe_enter_deep_sleep();
                    }
                    TIMER_ACTIVE_FS_GUARD => {
                        state.evaluate_primary_monitor();
                    }
                    TIMER_SCREENSAVER_IDLE => {
                        state.check_idle_screensaver();
                    }
                    TIMER_SS_FADE_DONE => {
                        state.finish_exit_screensaver();
                    }
                    TIMER_BOOT_SETTLE => {
                        let lang = state.config.language.resolve();
                        let tray_ok = state.tray.ensure_added(lang);
                        state.verify_and_heal_hosts();
                        state.boot_settle_step = state.boot_settle_step.saturating_add(1);
                        let next_ms = match state.boot_settle_step {
                            1 => Some(3500),
                            2 => Some(7000),
                            3..=5 if !tray_ok => Some(10_000),
                            _ => None,
                        };
                        if let Some(ms) = next_ms {
                            let _ = SetTimer(hwnd, TIMER_BOOT_SETTLE, ms, None);
                        } else {
                            let _ = KillTimer(hwnd, TIMER_BOOT_SETTLE);
                        }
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

fn query_user_idle_ms() -> u64 {
    let mut lii = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    unsafe {
        if GetLastInputInfo(&mut lii).as_bool() {
            GetTickCount().wrapping_sub(lii.dwTime) as u64
        } else {
            0
        }
    }
}

pub(crate) fn should_trigger_idle_screensaver(
    idle_ms: u64,
    threshold_mins: u32,
    has_video: bool,
    manual_paused: bool,
    session_blocked: bool,
    app_or_battery_blocked: bool,
) -> bool {
    if threshold_mins == 0
        || !has_video
        || manual_paused
        || session_blocked
        || app_or_battery_blocked
    {
        return false;
    }
    let threshold_ms = (threshold_mins as u64).saturating_mul(60_000);
    idle_ms >= threshold_ms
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

    #[test]
    fn idle_screensaver_respects_threshold_and_safety_gates() {
        assert!(!should_trigger_idle_screensaver(300_000, 0, true, false, false, false));
        assert!(!should_trigger_idle_screensaver(59_999, 1, true, false, false, false));
        assert!(should_trigger_idle_screensaver(60_000, 1, true, false, false, false));
        assert!(!should_trigger_idle_screensaver(300_000, 1, false, false, false, false));
        assert!(!should_trigger_idle_screensaver(300_000, 1, true, true, false, false));
        assert!(!should_trigger_idle_screensaver(300_000, 1, true, false, true, false));
        assert!(!should_trigger_idle_screensaver(300_000, 1, true, false, false, true));
    }
}
