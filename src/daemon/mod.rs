pub mod crash;
mod eco;
mod screensaver_ctl;
pub mod self_test;
mod wnd_proc;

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

use crate::config::{AppConfig, BatteryPolicy, PlaylistScheduler, PLAYLIST_ON_BOOT, PLAYLIST_ON_VIDEO_END};
use crate::{config, i18n, ipc};
use crate::desktop::host::{probe_desktop_anchor, DesktopTopology, HostHealth, WallpaperHostWindow};
use crate::desktop::screensaver::ScreensaverWindow;
use crate::desktop::static_wall::{
    capture_original_wallpaper, restore_original_wallpaper, sync_first_frame_async, FirstFrameRequest,
};
use crate::desktop::{primary_monitor, MonitorDescriptor};
use crate::ipc::{DaemonTelemetry, FlightRecorder, IpcCommand, MonitorStatusSnapshot};
use crate::monitor::occlusion::{compute_primary_occlusion, AppRules};
use crate::monitor::power::{PowerEvent, PowerWatcher};
use crate::monitor::{
    acknowledge_occlusion_dirty, evaluate_eco_state, visible_playback, WinEventWatcher,
    WM_OCCLUSION_DIRTY,
};
use crate::player::gpu::GpuContext;
use crate::player::worker::MonitorPlayer;
use crate::player::{current_working_set_mb, set_eco_qos, set_low_memory_priority, PlaybackState};
use crate::tray::{
    pick_video_file, TrayIcon, CMD_NEXT_WALL, CMD_OPEN_SETTINGS, CMD_PICK_VIDEO, CMD_QUIT,
    CMD_REATTACH, CMD_RECENT_BASE, CMD_RECENT_MAX, CMD_SCREENSAVER, CMD_TOGGLE_PAUSE,
    CMD_TRIM_VRAM, WM_TRAY_ICON,
};


use wnd_proc::ctrl_wnd_proc;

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
    flight: Arc<RwLock<FlightRecorder>>,
    status_queried: Arc<AtomicBool>,
    telemetry_timer_active: Arc<AtomicBool>,
    last_telemetry_query: Option<Instant>,
    taskbar_created_msg: u32,
    debounce_armed: bool,
    hibernate_deadline: Option<Instant>,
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
    screensaver_idle_timer_secs: Option<u32>,
    screensaver_cooldown_until: Option<Instant>,
}



thread_local! {
    static DAEMON: RefCell<Option<DaemonState>> = const { RefCell::new(None) };
    static DAEMON_PICKER_OPEN: Cell<bool> = const { Cell::new(false) };
}

fn playback_state_tag(s: PlaybackState) -> &'static str {
    match s {
        PlaybackState::Active => "Active",
        PlaybackState::EcoThrottled => "Eco",
        PlaybackState::Paused => "Paused",
        PlaybackState::Hibernated => "Hibernated",
        PlaybackState::NoVideo => "NoVideo",
    }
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


pub fn run_daemon(silent: bool) {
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
            let seeded_vp = config.video_path.clone();
            let seeded_flag = config.default_wallpaper_seeded;
            let _ = AppConfig::update_on_disk(|disk| {
                disk.default_wallpaper_seeded = seeded_flag;
                if !seeded_vp.is_empty() {
                    disk.add_to_library(&seeded_vp);
                    if disk.video_path.is_empty() {
                        disk.video_path = seeded_vp.clone();
                    }
                }
            });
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
                    config.video_path = next.clone();
                    let _ = AppConfig::update_on_disk(|disk| {
                        disk.video_path = next.clone();
                        disk.add_to_library(&next);
                    });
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
        let init_state = if config.manual_paused {
            PlaybackState::Paused
        } else {
            PlaybackState::Active
        };
        let flight = Arc::new(RwLock::new(FlightRecorder::new(playback_state_tag(init_state))));
        let status_queried = Arc::new(AtomicBool::new(false));
        let telemetry_timer_active = Arc::new(AtomicBool::new(false));
        ipc::spawn_ipc_server(
            ipc_tx,
            Arc::clone(&telemetry),
            Arc::clone(&flight),
            Arc::clone(&status_queried),
            Arc::clone(&telemetry_timer_active),
            ctrl_hwnd.0 as isize,
            WM_IPC_WAKE,
        );

        let mut last_static_synced = String::new();
        let first_frame = DaemonState::request_static_wallpaper(
            &mut config, Some(&gpu), &mut last_static_synced,
        );
        let (topology, slot) = build_primary_slot(
            &gpu, &config, ctrl_hwnd, init_state, config.fps_cap, first_frame,
        );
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
            flight,
            status_queried,
            telemetry_timer_active,
            last_telemetry_query: None,
            taskbar_created_msg,
            debounce_armed: false,
            hibernate_deadline: None,
            deep_sleep_timer_armed: false,
            active_fs_guard_armed: false,
            playlist_timer_mins: 0,
            hotkeys_registered: false,
            last_static_synced,
            last_gpu_recovery: None,
            playlist_scheduler,
            last_eof_advance: None,
            usage_checkpoint: Instant::now(),
            usage_paused: false,
            boot_settle_step: 0,
            effective_eco_qos: initial_eco_qos,
            screensaver: None,
            screensaver_active: false,
            screensaver_idle_timer_secs: None,
            screensaver_cooldown_until: None,
        };
        let need_boot_settle = silent || !state.tray.is_added();
        state.sync_hotkeys();
        state.sync_playlist_timer();
        state.sync_screensaver_idle_timer();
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
    first_frame: Option<FirstFrameRequest>,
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
                config.active_cover_offset_y(),
                config.dim_percent,
                initial_state,
                initial_fps_cap,
                config.speed_percent,
                config.playback_mode,
                eof_enabled,
                first_frame,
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

    fn maybe_sync_static_wallpaper(&mut self) -> Option<FirstFrameRequest> {
        Self::request_static_wallpaper(
            &mut self.config, self.gpu.as_ref(), &mut self.last_static_synced,
        )
    }

    fn request_static_wallpaper(
        config: &mut AppConfig,
        gpu: Option<&Arc<GpuContext>>,
        last_synced: &mut String,
    ) -> Option<FirstFrameRequest> {
        if !config.sync_static_wallpaper || config.video_path.is_empty() {
            if !last_synced.is_empty() {
                crate::desktop::static_wall::cancel_pending_sync();
                last_synced.clear();
            }
            return None;
        }
        let active_offset_x = config.active_cover_offset_x();
        let active_offset_y = config.active_cover_offset_y();
        let clamped_dim = config.dim_percent.min(60);
        let dimensions = primary_monitor().map(|m| (m.width(), m.height()));
        let sig = format!(
            "{}|{}|{}|{}|{:?}|{}",
            config.scale_mode.as_str(),
            active_offset_x,
            active_offset_y,
            clamped_dim,
            dimensions,
            config.video_path
        );
        if last_synced.eq_ignore_ascii_case(&sig) {
            return None;
        }
        if config.original_static_wallpaper.is_empty() {
            if let Some((orig_path, orig_pos)) = capture_original_wallpaper() {
                config.original_static_wallpaper = orig_path.clone();
                config.original_static_position = orig_pos;
                let _ = AppConfig::update_on_disk(|disk| {
                    if disk.original_static_wallpaper.is_empty() {
                        disk.original_static_wallpaper = orig_path.clone();
                        disk.original_static_position = orig_pos;
                    }
                });
            }
        }
        let request = sync_first_frame_async(
            config.video_path.clone(),
            config.scale_mode,
            active_offset_x,
            active_offset_y,
            clamped_dim,
            gpu.cloned(),
        )?;
        *last_synced = sig;
        Some(request)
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
            let usage = self.config.usage_seconds;
            let _ = AppConfig::update_on_disk(|disk| {
                disk.usage_seconds = disk.usage_seconds.max(usage);
            });
        }
    }

    fn switch_global_video(&mut self, path: String) {
        self.sync_usage_into_config();
        let usage = self.config.usage_seconds;
        self.config.video_path = path.clone();
        self.config.add_to_library(&path);
        self.config.manual_paused = false;
        if let Ok(merged) = AppConfig::update_on_disk(|disk| {
            disk.video_path = path.clone();
            disk.add_to_library(&path);
            disk.manual_paused = false;
            disk.usage_seconds = disk.usage_seconds.max(usage);
        }) {
            self.config = merged;
        }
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
        let next_paused = !self.config.manual_paused;
        let usage = self.config.usage_seconds;
        self.config.manual_paused = next_paused;
        if let Ok(merged) = AppConfig::update_on_disk(|disk| {
            disk.manual_paused = next_paused;
            disk.usage_seconds = disk.usage_seconds.max(usage);
        }) {
            self.config = merged;
        }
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
            crate::player::trim_working_set();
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
        assert!(!screensaver_ctl::should_trigger_idle_screensaver(300_000, 0, true, false, false, false));
        assert!(!screensaver_ctl::should_trigger_idle_screensaver(29_999, 30, true, false, false, false));
        assert!(screensaver_ctl::should_trigger_idle_screensaver(30_000, 30, true, false, false, false));
        assert!(!screensaver_ctl::should_trigger_idle_screensaver(59_999, 60, true, false, false, false));
        assert!(screensaver_ctl::should_trigger_idle_screensaver(60_000, 60, true, false, false, false));
        assert!(!screensaver_ctl::should_trigger_idle_screensaver(300_000, 60, false, false, false, false));
        assert!(!screensaver_ctl::should_trigger_idle_screensaver(300_000, 60, true, true, false, false));
        assert!(!screensaver_ctl::should_trigger_idle_screensaver(300_000, 60, true, false, true, false));
        assert!(!screensaver_ctl::should_trigger_idle_screensaver(300_000, 60, true, false, false, true));
    }

    #[test]
    fn wasapi_audio_guard_probes_cleanly() {
        let _playing: bool = screensaver_ctl::is_system_audio_playing();
    }
}
