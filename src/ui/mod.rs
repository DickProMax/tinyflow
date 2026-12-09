pub mod renderer;
pub mod theme;
pub mod thumbnails;

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromPoint, MonitorFromWindow,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, PAINTSTRUCT,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_ESCAPE};
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DispatchMessageW, FindWindowW, GetClientRect,
    GetMessageW, KillTimer, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassExW,
    SendMessageW, SetCursor, SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow,
    TranslateMessage, HICON, ICON_BIG, ICON_SMALL, IDC_ARROW, IDC_HAND, MINMAXINFO, MSG,
    SWP_NOACTIVATE, SWP_NOZORDER, SW_RESTORE, SW_SHOW, WM_APP, WM_CLOSE, WM_DESTROY,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_DROPFILES, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_SETICON, WM_SETTINGCHANGE, WM_SIZE,
    WM_TIMER, WNDCLASSEXW, WS_EX_ACCEPTFILES, WS_EX_NOREDIRECTIONBITMAP, WS_OVERLAPPEDWINDOW,
};

use crate::config::{
    is_supported_video_file, set_autostart_enabled, AppConfig, BatteryPolicy, MultiMonitorMode,
    OcclusionMode, PlaylistOrder, PlaylistScheduler, ScaleMode, UiThemeStyle, PLAYLIST_ON_BOOT,
    PLAYLIST_ON_VIDEO_END,
};
use crate::i18n::{tr, Lang, LanguageSetting};
use crate::icon::{create_window_icons, render_app_icon_bgra};
use crate::install::{
    detect_install_status, install_self, open_install_folder, open_releases_page, uninstall_self,
    InstallStatus, APP_VERSION,
};
use crate::ipc::{self, DaemonTelemetry};
use crate::monitor::occlusion::enumerate_running_window_apps;
use crate::tray::{pick_executable_name, pick_video_files};
use renderer::D2DRenderer;
use theme::{apply_win11_mica, is_system_dark_mode, rgba, ThemePalette};
use thumbnails::{ThumbnailLoader, WM_THUMBNAIL_READY};

const SETTINGS_CLASS: PCWSTR = w!("TinyFlowSettingsWindow");
const BRAND_ICON_KEY: &str = "__tinyflow_brand_icon__";
const TIMER_TELEMETRY_POLL: usize = 101;
const WM_OPTIMIZE_DONE: u32 = WM_APP + 41;
const DEFAULT_W_DIP: i32 = 780;
const DEFAULT_H_DIP: i32 = 560;
const MIN_W_DIP: i32 = 680;
const MIN_H_DIP: i32 = 460;
const HEADER_H: f32 = 50.0;
const STATUS_BAR_H: f32 = 30.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Wallpapers,
    EcoPlayback,
    SystemDiag,
}

#[derive(Debug, Clone)]
enum Action {
    SelectTab(Tab),
    CycleLanguage,
    SetLanguage(LanguageSetting),
    SetUiTheme(UiThemeStyle),
    SelectMonitor(usize),
    SetMultiMonitorMode(MultiMonitorMode),
    ImportVideo,
    ApplyVideo(String),
    CreateGroup,
    SelectGroup(String),
    DeleteActiveGroup,
    ToggleGroupEditMode,
    PlayActiveGroup,
    ToggleVideoInActiveGroup(String),
    ClearActiveGroup,
    NextInGroup,
    RemoveLibraryVideo(String),
    CleanMissingVideos,
    SetLightVideo(String),
    SetDarkVideo(String),
    OptimizeActiveVideo(String),
    SetScaleMode(ScaleMode),
    SetFpsCap(u32),
    SetSpeedPercent(u32),
    SetDimPercent(u8),
    SetOcclusionMode(OcclusionMode),
    SetHibernateDelay(u32),
    ToggleHibernateFullscreen,
    TogglePauseBatterySaver,
    ToggleSyncStatic,
    ToggleHotkeys,
    SetBatteryPolicy(BatteryPolicy),
    SetPlaylistInterval(u32),
    SetPlaylistOrder(PlaylistOrder),
    TogglePreferIgpu,
    ToggleEcoQos,
    ToggleThemeAutoSwitch,
    ToggleForceHibernateApp(String),
    ToggleIgnoreOcclusionApp(String),
    PickBlacklistExe,
    PickWhitelistExe,
    RefreshRunningApps,
    ToggleAutostart,
    ToggleManualPause,
    StartDaemon,
    InstallToMachine,
    DismissInstallBanner,
    OpenInstallFolder,
    OpenReleases,
    ReattachDesktop,
    TrimVram,
    UninstallApp,
    QuitDaemon,
}

struct HitRegion {
    rect: D2D_RECT_F,
    action: Action,
}

struct SettingsApp {
    hwnd: HWND,
    renderer: D2DRenderer,
    palette: ThemePalette,
    config: AppConfig,
    lang: Lang,
    telemetry: Option<DaemonTelemetry>,
    install_status: InstallStatus,
    thumbs: ThumbnailLoader,
    tab: Tab,
    selected_monitor: usize,
    mouse_x: f32,
    mouse_y: f32,
    scroll_y: f32,
    max_scroll: f32,
    hits: Vec<HitRegion>,
    icon_big: Option<HICON>,
    icon_small: Option<HICON>,
    toast: Option<String>,
    confirm_uninstall: bool,
    optimizing: bool,
    optimize_rx: Option<Receiver<Result<PathBuf, String>>>,
    missing_paths: HashSet<String>,
    running_apps: Vec<String>,
    editing_group: bool,
}

/// Modal dialogs and OS-blocking tasks MUST execute outside `SETTINGS_APP`'s `RefCell` borrow,
/// because Win32 modal loops (`IFileOpenDialog::Show`, `MessageBoxW`) synchronously send
/// `WM_ENABLE`, `WM_ACTIVATE`, `WM_PAINT`, `WM_TIMER`, etc. back into `settings_wnd_proc`.
enum DeferredUiTask {
    PickVideo { hwnd: HWND, lang: Lang },
    PickBlacklistExe { hwnd: HWND, lang: Lang },
    PickWhitelistExe { hwnd: HWND, lang: Lang },
    Uninstall,
}

thread_local! {
    static SETTINGS_APP: RefCell<Option<SettingsApp>> = const { RefCell::new(None) };
    static SETTINGS_MODAL_OPEN: Cell<bool> = const { Cell::new(false) };
}

/// Entry point for the unified TinyFlow UI window (`--settings`).
/// Closing the window returns TinyFlow to the system tray and terminates this UI process so
/// Windows reclaims 100% of Direct2D/Mica UI memory while the wallpaper engine keeps running.
pub fn run_settings_window(auto_start_daemon: bool) {
    unsafe {
        if let Ok(existing) = FindWindowW(SETTINGS_CLASS, None) {
            if !existing.0.is_null() {
                let _ = ShowWindow(existing, SW_RESTORE);
                let _ = SetForegroundWindow(existing);
                return;
            }
        }

        // Ensure the background wallpaper engine is always running as one unified app when the
        // window is opened directly (without spawning a second UI window).
        if auto_start_daemon && ipc::query_telemetry().is_none() {
            if let Ok(exe) = std::env::current_exe() {
                if std::process::Command::new(exe).arg("--silent").spawn().is_ok() {
                    for _ in 0..8 {
                        std::thread::sleep(std::time::Duration::from_millis(60));
                        if ipc::query_telemetry().is_some() {
                            break;
                        }
                    }
                }
            }
        }

        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(settings_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: SETTINGS_CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);

        let ex_style = WS_EX_NOREDIRECTIONBITMAP | WS_EX_ACCEPTFILES;
        let Ok(hwnd) = CreateWindowExW(
            ex_style,
            SETTINGS_CLASS,
            w!("TinyFlow"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            DEFAULT_W_DIP,
            DEFAULT_H_DIP,
            None,
            None,
            hinst,
            None,
        ) else {
            CoUninitialize();
            return;
        };

        // Size exact DPI-scaled client area and center on primary monitor before showing.
        let dpi_u32 = GetDpiForWindow(hwnd).max(96);
        let (win_x, win_y, win_w, win_h) =
            compute_centered_window_rect(DEFAULT_W_DIP, DEFAULT_H_DIP, dpi_u32, ex_style);
        let _ = SetWindowPos(
            hwnd,
            None,
            win_x,
            win_y,
            win_w,
            win_h,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );

        let (icon_big, icon_small) = create_window_icons(dpi_u32);
        if let Some(ic) = icon_big {
            SendMessageW(
                hwnd,
                WM_SETICON,
                WPARAM(ICON_BIG as usize),
                LPARAM(ic.0 as isize),
            );
        }
        if let Some(ic) = icon_small.or(icon_big) {
            SendMessageW(
                hwnd,
                WM_SETICON,
                WPARAM(ICON_SMALL as usize),
                LPARAM(ic.0 as isize),
            );
        }

        DragAcceptFiles(hwnd, true);

        let config = AppConfig::load();
        let lang = config.language.resolve();

        let palette = ThemePalette::from_system_with_style(config.ui_theme);
        apply_win11_mica(hwnd, palette.dark);

        let mut cr = RECT::default();
        let _ = GetClientRect(hwnd, &mut cr);
        let dpi = GetDpiForWindow(hwnd).max(96) as f32;

        let Ok(mut renderer) = D2DRenderer::new(
            hwnd,
            (cr.right - cr.left).max(64) as u32,
            (cr.bottom - cr.top).max(64) as u32,
            dpi,
            lang,
        ) else {
            if let Some(ic) = icon_big {
                let _ = DestroyIcon(ic);
            }
            if let Some(ic) = icon_small {
                let _ = DestroyIcon(ic);
            }
            CoUninitialize();
            return;
        };

        if let Some(bgra) = render_app_icon_bgra(64) {
            renderer.upload_thumbnail(BRAND_ICON_KEY, 64, 64, &bgra);
        }

        let mut thumbs = ThumbnailLoader::new(hwnd);
        let mut missing_paths = HashSet::new();
        for path in &config.library {
            if Path::new(path).exists() {
                thumbs.request(path);
            } else {
                missing_paths.insert(path.clone());
            }
        }
        let running_apps = enumerate_running_window_apps();
        let telemetry = ipc::query_telemetry();
        let install_status = detect_install_status();

        let mut app = SettingsApp {
            hwnd,
            renderer,
            palette,
            config,
            lang,
            telemetry,
            install_status,
            thumbs,
            tab: Tab::Wallpapers,
            selected_monitor: 0,
            mouse_x: -1.0,
            mouse_y: -1.0,
            scroll_y: 0.0,
            max_scroll: 0.0,
            hits: Vec::new(),
            icon_big,
            icon_small,
            toast: None,
            confirm_uninstall: false,
            optimizing: false,
            optimize_rx: None,
            missing_paths,
            running_apps,
            editing_group: false,
        };
        app.render();

        SETTINGS_APP.with(|cell| {
            *cell.borrow_mut() = Some(app);
        });

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetTimer(hwnd, TIMER_TELEMETRY_POLL, 1000, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = KillTimer(hwnd, TIMER_TELEMETRY_POLL);
        SETTINGS_APP.with(|cell| {
            if let Some(app) = cell.borrow_mut().take() {
                if let Some(ic) = app.icon_big {
                    let _ = DestroyIcon(ic);
                }
                if let Some(ic) = app.icon_small {
                    let _ = DestroyIcon(ic);
                }
            }
        });
        CoUninitialize();
    }
}

unsafe fn compute_centered_window_rect(
    client_w_dip: i32,
    client_h_dip: i32,
    window_dpi: u32,
    ex_style: windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE,
) -> (i32, i32, i32, i32) {
    let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
    let mut mon_dpi_x = 96u32;
    let mut mon_dpi_y = 96u32;
    let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut mon_dpi_x, &mut mon_dpi_y);
    let dpi = window_dpi.max(mon_dpi_x).max(96);

    let mut rc = RECT {
        left: 0,
        top: 0,
        right: (client_w_dip * dpi as i32) / 96,
        bottom: (client_h_dip * dpi as i32) / 96,
    };
    let _ = AdjustWindowRectExForDpi(&mut rc, WS_OVERLAPPEDWINDOW, false, ex_style, dpi);
    let desired_w = rc.right - rc.left;
    let desired_h = rc.bottom - rc.top;

    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let (work_l, work_t, work_w, work_h) = if GetMonitorInfoW(hmon, &mut mi).as_bool() {
        (
            mi.rcWork.left,
            mi.rcWork.top,
            mi.rcWork.right - mi.rcWork.left,
            mi.rcWork.bottom - mi.rcWork.top,
        )
    } else {
        (0, 0, 1920, 1080)
    };

    let px_w = desired_w.min((work_w - 24).max(480));
    let px_h = desired_h.min((work_h - 24).max(360));
    let x = work_l + (work_w - px_w) / 2;
    let y = work_t + (work_h - px_h) / 2;
    (x, y, px_w, px_h)
}

/// Re-clamps an open Settings window inside the nearest monitor's work area after a live
/// resolution or DPI scaling change so it never clips off-screen.
unsafe fn clamp_window_to_monitor(hwnd: HWND) {
    let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !GetMonitorInfoW(hmon, &mut mi).as_bool() {
        return;
    }
    let work_w = (mi.rcWork.right - mi.rcWork.left).max(480);
    let work_h = (mi.rcWork.bottom - mi.rcWork.top).max(360);
    let dpi = GetDpiForWindow(hwnd).max(96);
    let ex_style = WS_EX_NOREDIRECTIONBITMAP | WS_EX_ACCEPTFILES;
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: (DEFAULT_W_DIP * dpi as i32) / 96,
        bottom: (DEFAULT_H_DIP * dpi as i32) / 96,
    };
    let _ = AdjustWindowRectExForDpi(&mut rc, WS_OVERLAPPEDWINDOW, false, ex_style, dpi);
    let w = (rc.right - rc.left).min((work_w - 24).max(480));
    let h = (rc.bottom - rc.top).min((work_h - 24).max(360));
    let x = mi.rcWork.left + (work_w - w) / 2;
    let y = mi.rcWork.top + (work_h - h) / 2;
    let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
}

impl SettingsApp {
    fn request_repaint(&self) {
        unsafe {
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    fn save_and_reload(&mut self, toast_msg: &str) {
        let _ = self.config.save();
        if ipc::send_command("RELOAD").is_some() {
            self.toast = Some(toast_msg.to_string());
        } else {
            self.toast = Some(tr(self.lang).toast_saved_offline.to_string());
        }
        self.telemetry = ipc::query_telemetry();
        self.request_repaint();
    }

    /// Launches the background `tinyflow.exe` wallpaper daemon inside the current user's desktop
    /// session if it is not yet running, and waits briefly for IPC telemetry to come online.
    fn ensure_daemon_running(&mut self) -> bool {
        if ipc::send_command("RELOAD").is_some() {
            self.telemetry = ipc::query_telemetry();
            return true;
        }
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        if std::process::Command::new(exe).arg("--silent").spawn().is_err() {
            return false;
        }
        for _ in 0..8 {
            std::thread::sleep(std::time::Duration::from_millis(80));
            if let Some(tele) = ipc::query_telemetry() {
                self.telemetry = Some(tele);
                return true;
            }
        }
        true
    }

    fn apply_language(&mut self, setting: LanguageSetting) {
        self.config.language = setting;
        let resolved = setting.resolve();
        if resolved != self.lang {
            self.lang = resolved;
            self.renderer.set_language(resolved);
        }
        let msg = tr(self.lang).toast_saved;
        self.save_and_reload(msg);
    }

    fn import_paths(&mut self, paths: Vec<String>) {
        let mut valid = Vec::new();
        for p in paths {
            if is_supported_video_file(Path::new(&p)) {
                self.config.add_to_library(&p);
                self.thumbs.request(&p);
                valid.push(p);
            }
        }
        if valid.is_empty() {
            self.toast = Some(tr(self.lang).toast_unsupported.to_string());
            self.request_repaint();
            return;
        }
        if self.editing_group && !self.config.active_group.is_empty() {
            // While editing a group, newly imported videos are added to the library ready to check in order.
            let msg = tr(self.lang).toast_saved;
            self.save_and_reload(msg);
        } else if let Some(first) = valid.into_iter().next() {
            self.apply_video_to_target(first);
        }
    }

    fn refresh_missing_paths(&mut self) {
        self.missing_paths.clear();
        for p in &self.config.library {
            if !Path::new(p).exists() {
                self.missing_paths.insert(p.clone());
            }
        }
    }

    fn apply_video_to_target(&mut self, path: String) {
        if !Path::new(&path).exists() {
            self.missing_paths.insert(path);
            self.toast = Some(tr(self.lang).toast_missing_file.to_string());
            self.request_repaint();
            return;
        }
        self.missing_paths.remove(&path);
        self.config.add_to_library(&path);
        self.thumbs.request(&path);
        self.config.manual_paused = false;

        if self.config.multi_monitor_mode != MultiMonitorMode::Independent {
            self.config.video_path = path.clone();
            // If theme auto-switch is active, update the current theme slot so user selection takes effect immediately.
            if self.config.theme_auto_switch {
                if is_system_dark_mode() {
                    self.config.dark_video_path = path;
                } else {
                    self.config.light_video_path = path;
                }
            }
        } else if let Some(dev) = self.selected_monitor_device() {
            self.config.set_monitor_video(&dev, path.clone());
            if self.config.video_path.is_empty() {
                self.config.video_path = path;
            }
        } else {
            self.config.video_path = path;
        }
        let _ = self.config.save();
        if ipc::send_command("RELOAD").is_some() {
            self.toast = Some(tr(self.lang).toast_saved.to_string());
            self.telemetry = ipc::query_telemetry();
        } else if self.ensure_daemon_running() {
            self.toast = Some(tr(self.lang).toast_engine_started.to_string());
        } else {
            self.toast = Some(tr(self.lang).toast_saved_offline.to_string());
        }
        self.request_repaint();
    }

    fn start_eco_optimize(&mut self, path: String) {
        if self.optimizing || path.is_empty() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.optimize_rx = Some(rx);
        self.optimizing = true;
        self.toast = Some(tr(self.lang).toast_optimizing.to_string());
        self.request_repaint();

        let hwnd_raw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let result = crate::player::transcode::optimize_video_for_eco(&path);
            let _ = tx.send(result);
            unsafe {
                let _ = PostMessageW(
                    HWND(hwnd_raw as *mut _),
                    WM_OPTIMIZE_DONE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }

    fn handle_optimize_done(&mut self) {
        self.optimizing = false;
        let Some(rx) = self.optimize_rx.take() else {
            return;
        };
        if let Ok(result) = rx.try_recv() {
            match result {
                Ok(out_path) => {
                    let out_str = out_path.to_string_lossy().to_string();
                    self.apply_video_to_target(out_str);
                    self.toast = Some(tr(self.lang).toast_optimized_ok.to_string());
                    self.request_repaint();
                }
                Err(e) => {
                    self.toast = Some(e);
                    self.request_repaint();
                }
            }
        }
    }

    fn selected_monitor_device(&self) -> Option<String> {
        let tele = self.telemetry.as_ref()?;
        tele.monitors
            .get(self.selected_monitor)
            .or_else(|| tele.monitors.first())
            .map(|m| m.device_name.clone())
    }

    fn active_video_for_selected(&self) -> &str {
        let dark = is_system_dark_mode();
        if let Some(dev) = self.selected_monitor_device() {
            self.config.video_for_monitor(&dev, dark)
        } else {
            self.config.effective_global_video(dark)
        }
    }

    fn handle_click(&mut self) -> Option<DeferredUiTask> {
        let mx = self.mouse_x;
        let my = self.mouse_y;
        let hit = self
            .hits
            .iter()
            .rev()
            .find(|h| pt_in_rect(mx, my, h.rect))
            .map(|h| h.action.clone());

        let Some(action) = hit else {
            if self.confirm_uninstall {
                self.confirm_uninstall = false;
                self.request_repaint();
            }
            return None;
        };

        if !matches!(action, Action::UninstallApp) {
            self.confirm_uninstall = false;
        }

        let s = tr(self.lang);
        match action {
            Action::SelectTab(tab) => {
                if self.tab != tab {
                    self.tab = tab;
                    self.scroll_y = 0.0;
                    self.toast = None;
                    if tab == Tab::EcoPlayback {
                        self.running_apps = enumerate_running_window_apps();
                    }
                    self.request_repaint();
                }
            }
            Action::CycleLanguage => {
                let next = match self.lang {
                    Lang::Zh => LanguageSetting::Ja,
                    Lang::Ja => LanguageSetting::En,
                    Lang::En => LanguageSetting::Es,
                    Lang::Es => LanguageSetting::Fr,
                    Lang::Fr => LanguageSetting::Zh,
                };
                self.apply_language(next);
            }
            Action::SetLanguage(setting) => self.apply_language(setting),
            Action::SetUiTheme(style) => {
                self.config.ui_theme = style;
                self.palette = ThemePalette::from_system_with_style(style);
                self.save_and_reload(s.toast_saved);
            }
            Action::SelectMonitor(idx) => {
                self.selected_monitor = idx;
                self.request_repaint();
            }
            Action::SetMultiMonitorMode(mode) => {
                self.config.multi_monitor_mode = mode;
                self.save_and_reload(s.toast_saved);
            }
            Action::ImportVideo => {
                return Some(DeferredUiTask::PickVideo {
                    hwnd: self.hwnd,
                    lang: self.lang,
                });
            }
            Action::ApplyVideo(path) => self.apply_video_to_target(path),
            Action::CreateGroup => {
                self.config.create_group(s.lbl_group_prefix);
                self.editing_group = true;
                self.save_and_reload(s.toast_group_created);
            }
            Action::SelectGroup(name) => {
                self.config.active_group = name.clone();
                if name.is_empty() {
                    self.editing_group = false;
                    self.save_and_reload(s.toast_saved);
                } else {
                    let pool = self.config.active_playlist_pool();
                    if pool.is_empty() {
                        self.editing_group = true;
                        self.save_and_reload(s.toast_group_created);
                    } else {
                        self.editing_group = false;
                        if pool.len() > 1 && self.config.playlist_interval_mins == 0 {
                            self.config.playlist_interval_mins = PLAYLIST_ON_VIDEO_END;
                        }
                        let cur = self.active_video_for_selected().to_string();
                        if !pool.iter().any(|p| p.eq_ignore_ascii_case(&cur)) {
                            let target = match self.config.playlist_order {
                                PlaylistOrder::Sequential => pool[0].clone(),
                                PlaylistOrder::Random => PlaylistScheduler::new()
                                    .pick_next(&pool, "", PlaylistOrder::Random)
                                    .unwrap_or_else(|| pool[0].clone()),
                            };
                            self.apply_video_to_target(target);
                        } else {
                            self.save_and_reload(s.toast_saved);
                        }
                    }
                }
            }
            Action::DeleteActiveGroup => {
                let name = self.config.active_group.clone();
                if !name.is_empty() {
                    self.config.delete_group(&name);
                    self.editing_group = false;
                    self.save_and_reload(s.toast_group_deleted);
                }
            }
            Action::ToggleGroupEditMode => {
                if self.config.active_group.is_empty() {
                    return None;
                }
                self.editing_group = !self.editing_group;
                if !self.editing_group {
                    let pool = self.config.active_playlist_pool();
                    if pool.len() > 1 && self.config.playlist_interval_mins == 0 {
                        self.config.playlist_interval_mins = PLAYLIST_ON_VIDEO_END;
                    }
                    let cur = self.active_video_for_selected().to_string();
                    if !pool.is_empty() && !pool.iter().any(|p| p.eq_ignore_ascii_case(&cur)) {
                        let target = match self.config.playlist_order {
                            PlaylistOrder::Sequential => pool[0].clone(),
                            PlaylistOrder::Random => PlaylistScheduler::new()
                                .pick_next(&pool, "", PlaylistOrder::Random)
                                .unwrap_or_else(|| pool[0].clone()),
                        };
                        self.apply_video_to_target(target);
                        return None;
                    }
                    self.save_and_reload(s.toast_saved);
                } else {
                    self.request_repaint();
                }
            }
            Action::PlayActiveGroup => {
                let pool = self.config.active_playlist_pool();
                if pool.is_empty() {
                    self.editing_group = true;
                    self.toast = Some(s.toast_group_empty.to_string());
                    self.request_repaint();
                } else {
                    self.editing_group = false;
                    if pool.len() > 1 && self.config.playlist_interval_mins == 0 {
                        self.config.playlist_interval_mins = PLAYLIST_ON_VIDEO_END;
                    }
                    let target = match self.config.playlist_order {
                        PlaylistOrder::Sequential => pool[0].clone(),
                        PlaylistOrder::Random => PlaylistScheduler::new()
                            .pick_next(&pool, "", PlaylistOrder::Random)
                            .unwrap_or_else(|| pool[0].clone()),
                    };
                    self.apply_video_to_target(target);
                }
            }
            Action::ToggleVideoInActiveGroup(path) => {
                if self.config.active_group.is_empty() {
                    return None;
                }
                let ord = self.config.toggle_video_in_active_group(&path);
                let msg = match ord {
                    Some(n) => format!("{} (#{})", s.toast_group_added, n),
                    None => s.toast_group_removed.to_string(),
                };
                self.save_and_reload(&msg);
            }
            Action::ClearActiveGroup => {
                self.config.clear_active_group_videos();
                self.editing_group = true;
                self.save_and_reload(s.toast_saved);
            }
            Action::NextInGroup => {
                let _ = self.config.save();
                if ipc::send_command("NEXT").is_some() {
                    std::thread::sleep(std::time::Duration::from_millis(80));
                    self.config = AppConfig::load();
                    self.telemetry = ipc::query_telemetry();
                    self.toast = Some(s.toast_switched_next.to_string());
                    self.request_repaint();
                } else {
                    let pool = self.config.manual_next_pool();
                    let cur = self.active_video_for_selected().to_string();
                    let mut sched = PlaylistScheduler::new();
                    if let Some(next) = sched.pick_next(&pool, &cur, self.config.playlist_order) {
                        self.apply_video_to_target(next);
                        self.toast = Some(s.toast_switched_next.to_string());
                        self.request_repaint();
                    }
                }
            }
            Action::RemoveLibraryVideo(path) => {
                self.config.remove_from_library(&path);
                self.missing_paths.remove(&path);
                self.save_and_reload(s.toast_saved);
            }
            Action::CleanMissingVideos => {
                let removed = self.config.prune_missing_library();
                self.refresh_missing_paths();
                if removed > 0 {
                    self.save_and_reload(s.toast_cleaned_missing);
                } else {
                    self.request_repaint();
                }
            }
            Action::SetLightVideo(path) => {
                self.config.light_video_path = path;
                self.config.theme_auto_switch = true;
                self.save_and_reload(s.toast_saved);
            }
            Action::SetDarkVideo(path) => {
                self.config.dark_video_path = path;
                self.config.theme_auto_switch = true;
                self.save_and_reload(s.toast_saved);
            }
            Action::OptimizeActiveVideo(path) => self.start_eco_optimize(path),
            Action::SetScaleMode(m) => {
                self.config.scale_mode = m;
                self.save_and_reload(s.toast_saved);
            }
            Action::SetFpsCap(fps) => {
                self.config.fps_cap = fps;
                self.save_and_reload(s.toast_saved);
            }
            Action::SetSpeedPercent(spd) => {
                self.config.speed_percent = spd;
                self.save_and_reload(s.toast_saved);
            }
            Action::SetDimPercent(dim) => {
                self.config.dim_percent = dim;
                self.save_and_reload(s.toast_saved);
            }
            Action::SetOcclusionMode(m) => {
                self.config.occlusion_mode = m;
                self.save_and_reload(s.toast_saved);
            }
            Action::SetHibernateDelay(secs) => {
                self.config.hibernate_delay_secs = secs;
                self.save_and_reload(s.toast_saved);
            }
            Action::ToggleHibernateFullscreen => {
                self.config.hibernate_on_fullscreen = !self.config.hibernate_on_fullscreen;
                self.save_and_reload(s.toast_saved);
            }
            Action::TogglePauseBatterySaver => {
                self.config.pause_on_battery_saver = !self.config.pause_on_battery_saver;
                self.save_and_reload(s.toast_saved);
            }
            Action::ToggleSyncStatic => {
                let turning_off = self.config.sync_static_wallpaper;
                self.config.sync_static_wallpaper = !self.config.sync_static_wallpaper;
                let msg = if turning_off && !self.config.original_static_wallpaper.is_empty() {
                    s.toast_static_restored
                } else {
                    s.toast_saved
                };
                self.save_and_reload(msg);
            }
            Action::ToggleHotkeys => {
                self.config.hotkeys_enabled = !self.config.hotkeys_enabled;
                self.save_and_reload(s.toast_saved);
            }
            Action::SetBatteryPolicy(p) => {
                self.config.battery_policy = p;
                self.save_and_reload(s.toast_saved);
            }
            Action::SetPlaylistInterval(mins) => {
                self.config.playlist_interval_mins = mins;
                self.save_and_reload(s.toast_saved);
            }
            Action::SetPlaylistOrder(order) => {
                self.config.playlist_order = order;
                // Automatically enable end-of-video switching when picking Loop/Shuffle from Off
                // with 2+ videos available, so clicking Random/Loop immediately takes effect!
                if self.config.playlist_interval_mins == 0
                    && self.config.active_playlist_pool().len() > 1
                {
                    self.config.playlist_interval_mins = PLAYLIST_ON_VIDEO_END;
                }
                self.save_and_reload(s.toast_saved);
            }
            Action::TogglePreferIgpu => {
                self.config.prefer_igpu = !self.config.prefer_igpu;
                self.save_and_reload(s.toast_saved);
            }
            Action::ToggleEcoQos => {
                self.config.eco_qos = !self.config.eco_qos;
                self.save_and_reload(s.toast_saved);
            }
            Action::ToggleThemeAutoSwitch => {
                self.config.theme_auto_switch = !self.config.theme_auto_switch;
                self.save_and_reload(s.toast_saved);
            }
            Action::ToggleForceHibernateApp(proc_name) => {
                toggle_app_rule(&mut self.config.force_hibernate_apps, &proc_name);
                self.save_and_reload(s.toast_saved);
            }
            Action::ToggleIgnoreOcclusionApp(proc_name) => {
                toggle_app_rule(&mut self.config.ignore_occlusion_apps, &proc_name);
                self.save_and_reload(s.toast_saved);
            }
            Action::PickBlacklistExe => {
                return Some(DeferredUiTask::PickBlacklistExe {
                    hwnd: self.hwnd,
                    lang: self.lang,
                });
            }
            Action::PickWhitelistExe => {
                return Some(DeferredUiTask::PickWhitelistExe {
                    hwnd: self.hwnd,
                    lang: self.lang,
                });
            }
            Action::RefreshRunningApps => {
                self.running_apps = enumerate_running_window_apps();
                self.request_repaint();
            }
            Action::ToggleAutostart => {
                let target = !self.config.autostart;
                if set_autostart_enabled(target) {
                    self.config.autostart = target;
                    self.save_and_reload(s.toast_saved);
                }
            }
            Action::ToggleManualPause => {
                if self.telemetry.is_none() {
                    self.config.manual_paused = false;
                    let _ = self.config.save();
                    if self.ensure_daemon_running() {
                        self.toast = Some(s.toast_engine_started.to_string());
                    }
                    self.request_repaint();
                } else {
                    self.config.manual_paused = !self.config.manual_paused;
                    self.save_and_reload(s.toast_saved);
                }
            }
            Action::StartDaemon => {
                self.config.manual_paused = false;
                let _ = self.config.save();
                if self.ensure_daemon_running() {
                    self.toast = Some(s.toast_engine_started.to_string());
                } else {
                    self.toast = Some(s.toast_saved_offline.to_string());
                }
                self.request_repaint();
            }
            Action::InstallToMachine => {
                let relaunch = self.telemetry.is_some();
                match install_self(self.config.autostart, relaunch) {
                    Ok(_) => {
                        self.install_status = detect_install_status();
                        self.config.dismiss_install_banner = true;
                        let _ = self.config.save();
                        self.telemetry = ipc::query_telemetry();
                        self.toast = Some(s.toast_installed.to_string());
                    }
                    Err(e) => {
                        self.toast = Some(e);
                    }
                }
                self.request_repaint();
            }
            Action::DismissInstallBanner => {
                self.config.dismiss_install_banner = true;
                let _ = self.config.save();
                self.request_repaint();
            }
            Action::OpenInstallFolder => open_install_folder(),
            Action::OpenReleases => open_releases_page(),
            Action::ReattachDesktop => {
                let _ = ipc::send_command("REATTACH");
                self.telemetry = ipc::query_telemetry();
                self.toast = Some(s.toast_reattached.to_string());
                self.request_repaint();
            }
            Action::TrimVram => {
                let _ = ipc::send_command("TRIM");
                self.telemetry = ipc::query_telemetry();
                self.toast = Some(s.toast_trimmed.to_string());
                self.request_repaint();
            }
            Action::UninstallApp => {
                if !self.confirm_uninstall {
                    self.confirm_uninstall = true;
                    self.toast = Some(s.toast_confirm_uninstall.to_string());
                    self.request_repaint();
                } else {
                    return Some(DeferredUiTask::Uninstall);
                }
            }
            Action::QuitDaemon => {
                let _ = ipc::send_command("QUIT");
                unsafe {
                    PostQuitMessage(0);
                }
            }
        }
        None
    }

    fn render(&mut self) {
        for img in self.thumbs.poll_ready() {
            self.renderer
                .upload_thumbnail(&img.path, img.width, img.height, &img.bgra);
        }

        let w = self.renderer.width_dip();
        let h = self.renderer.height_dip();
        let body_top = HEADER_H;
        let body_bottom = (h - STATUS_BAR_H).max(body_top + 80.0);
        let body_h = body_bottom - body_top;

        self.hits.clear();
        self.renderer.begin_frame();
        self.renderer
            .draw_ambient_flow_backdrop(w, h, HEADER_H, &self.palette);

        self.draw_header(w);

        let clip = D2D_RECT_F {
            left: 0.0,
            top: body_top + 1.0,
            right: w,
            bottom: body_bottom,
        };
        unsafe {
            self.renderer.dc.PushAxisAlignedClip(
                &clip,
                windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_ALIASED,
            );
        }

        let pad_x = 18.0;
        let content_w = (w - pad_x * 2.0).max(260.0);
        let y_start = body_top + 12.0 - self.scroll_y;
        let end_y = match self.tab {
            Tab::Wallpapers => self.draw_wallpapers_page(pad_x, y_start, content_w),
            Tab::EcoPlayback => self.draw_eco_playback_page(pad_x, y_start, content_w),
            Tab::SystemDiag => self.draw_system_diag_page(pad_x, y_start, content_w),
        };

        let total_h = (end_y - y_start) + 20.0;
        self.max_scroll = (total_h - body_h).max(0.0);
        if self.scroll_y > self.max_scroll {
            self.scroll_y = self.max_scroll;
        }

        if self.max_scroll > 4.0 {
            let track_h = body_h - 16.0;
            let thumb_h = ((body_h / total_h) * track_h).clamp(24.0, track_h);
            let thumb_y = body_top + 8.0 + (self.scroll_y / self.max_scroll) * (track_h - thumb_h);
            self.renderer.fill_round_rect(
                rect(w - 7.0, thumb_y, w - 3.5, thumb_y + thumb_h),
                2.0,
                self.palette.control_border,
            );
        }

        unsafe {
            self.renderer.dc.PopAxisAlignedClip();
        }

        self.draw_status_bar(w, h);
        self.renderer.end_frame();
    }

    fn draw_header(&mut self, w: f32) {
        let p = self.palette;
        let s = tr(self.lang);

        // Left: brand icon (+ subtle ambient halo on prism themes) + title + version pill
        if p.ambient_waves {
            self.renderer.fill_circle(
                28.0,
                HEADER_H * 0.5,
                14.5,
                D2D1_COLOR_F {
                    a: if p.dark { 0.14 } else { 0.11 },
                    ..p.accent_end
                },
            );
        }
        let logo_rc = rect(16.0, 13.0, 40.0, 37.0);
        if !self.renderer.draw_bitmap_fit(BRAND_ICON_KEY, logo_rc) {
            self.renderer
                .fill_circle(28.0, HEADER_H * 0.5, 7.0, p.accent);
        }
        self.renderer.draw_text(
            "TinyFlow",
            rect(46.0, 0.0, 122.0, HEADER_H),
            &self.renderer.font_title,
            p.text_primary,
            false,
            false,
            true,
        );
        let ver_rc = rect(119.0, 16.0, 162.0, 34.0);
        self.renderer.fill_round_rect(ver_rc, 6.0, p.mint_soft);
        self.renderer
            .stroke_round_rect(ver_rc, 6.0, p.mint_border, 0.8);
        self.renderer.draw_text(
            &format!("v{}", APP_VERSION),
            ver_rc,
            &self.renderer.font_caption,
            p.mint_text,
            true,
            false,
            true,
        );

        // Center: frosted ocean-glass 3-tab Fluent pill switcher
        let tabs = [
            (Tab::Wallpapers, s.tab_wallpapers),
            (Tab::EcoPlayback, s.tab_eco),
            (Tab::SystemDiag, s.tab_system),
        ];
        let tab_w = 104.0;
        let rail_w = tab_w * 3.0 + 6.0;
        let rail_x = ((w - rail_w) * 0.5).clamp(170.0, (w - rail_w - 190.0).max(170.0));
        let rail_rc = rect(rail_x, 8.5, rail_x + rail_w, HEADER_H - 8.5);
        self.renderer
            .fill_glass(rail_rc, 9.5, p.card_bg, p.glass_rim);
        self.renderer
            .stroke_round_rect(rail_rc, 9.5, p.card_border, 1.0);

        for (i, (tab, label)) in tabs.iter().enumerate() {
            let tx = rail_x + 3.0 + i as f32 * tab_w;
            let trc = rect(tx, 10.5, tx + tab_w, HEADER_H - 10.5);
            let active = self.tab == *tab;
            let hov = pt_in_rect(self.mouse_x, self.mouse_y, trc);

            if active {
                self.renderer.fill_round_rect_gradient(trc, 6.0, p.accent_start, p.accent_mid, p.accent_end);
                self.renderer.draw_text(
                    label,
                    trc,
                    &self.renderer.font_body_semi,
                    p.accent_text,
                    true,
                    false,
                    true,
                );
            } else {
                if hov {
                    self.renderer.fill_round_rect(trc, 6.0, p.nav_hover);
                }
                self.renderer.draw_text(
                    label,
                    trc,
                    &self.renderer.font_body,
                    p.text_primary,
                    true,
                    false,
                    true,
                );
            }
            self.hits.push(HitRegion {
                rect: trc,
                action: Action::SelectTab(*tab),
            });
        }

        // Right: quick Language pill + Pause/Resume + Quit daemon
        let quit_rc = rect(w - 60.0, 10.0, w - 14.0, HEADER_H - 10.0);
        let pause_rc = rect(w - 138.0, 10.0, w - 66.0, HEADER_H - 10.0);
        let lang_rc = rect(w - 186.0, 10.0, w - 144.0, HEADER_H - 10.0);

        let lang_code = match self.lang {
            Lang::Zh => "中文",
            Lang::Ja => "日本",
            Lang::En => "EN",
            Lang::Es => "ES",
            Lang::Fr => "FR",
        };
        self.draw_button(lang_rc, lang_code, false, Action::CycleLanguage);

        if self.telemetry.is_none() {
            self.draw_button(pause_rc, s.btn_start_engine, true, Action::StartDaemon);
        } else {
            let pause_lbl = if self.config.manual_paused {
                s.btn_resume
            } else {
                s.btn_pause
            };
            self.draw_button(pause_rc, pause_lbl, false, Action::ToggleManualPause);
        }

        let quit_hov = pt_in_rect(self.mouse_x, self.mouse_y, quit_rc);
        if quit_hov {
            self.renderer
                .fill_round_rect(quit_rc, 6.0, rgba(248, 113, 113, 0.16));
        }
        self.renderer.draw_text(
            s.btn_quit,
            quit_rc,
            &self.renderer.font_small,
            if quit_hov { p.danger } else { p.text_secondary },
            true,
            false,
            true,
        );
        self.hits.push(HitRegion {
            rect: quit_rc,
            action: Action::QuitDaemon,
        });
    }

    fn draw_wallpapers_page(&mut self, x: f32, mut y: f32, w: f32) -> f32 {
        let p = self.palette;
        let s = tr(self.lang);

        // Compact portable-mode installation prompt banner (dismissible, hidden once installed).
        let show_install_banner = !self.config.dismiss_install_banner
            && matches!(
                self.install_status,
                InstallStatus::PortableInDownloads | InstallStatus::Portable
            );
        if show_install_banner {
            let brc = rect(x, y, x + w, y + 34.0);
            let tint = D2D1_COLOR_F {
                r: p.accent.r,
                g: p.accent.g,
                b: p.accent.b,
                a: if p.dark { 0.13 } else { 0.10 },
            };
            self.renderer.fill_round_rect(brc, 8.0, tint);
            self.renderer.stroke_round_rect(brc, 8.0, p.accent, 0.9);

            let tip = if self.install_status == InstallStatus::PortableInDownloads {
                s.banner_downloads
            } else {
                s.banner_portable
            };
            self.renderer.draw_text(
                tip,
                rect(x + 12.0, y, x + w - 126.0, y + 34.0),
                &self.renderer.font_small,
                p.text_primary,
                false,
                false,
                true,
            );
            self.draw_button(
                rect(x + w - 118.0, y + 5.0, x + w - 34.0, y + 29.0),
                s.btn_quick_install,
                true,
                Action::InstallToMachine,
            );
            let close_rc = rect(x + w - 28.0, y + 6.0, x + w - 6.0, y + 28.0);
            self.renderer.draw_text(
                "×",
                close_rc,
                &self.renderer.font_body_semi,
                p.text_secondary,
                true,
                false,
                true,
            );
            self.hits.push(HitRegion {
                rect: close_rc,
                action: Action::DismissInstallBanner,
            });
            y += 42.0;
        }

        // Row 1: Monitor selector + 2-mode MultiMonitor selector (Clone / Independent) + Import
        let bar_rc = rect(x, y, x + w, y + 42.0);
        self.renderer.fill_glass(bar_rc, 8.0, p.card_bg, p.glass_rim);
        self.renderer
            .stroke_round_rect(bar_rc, 8.0, p.card_border, 1.0);

        let right_reserved = 264.0;
        let mons = self
            .telemetry
            .as_ref()
            .map(|t| t.monitors.clone())
            .unwrap_or_default();

        if mons.is_empty() {
            self.draw_button(
                rect(x + 8.0, y + 7.0, x + 104.0, y + 35.0),
                s.btn_start_engine,
                true,
                Action::StartDaemon,
            );
            self.renderer.draw_text(
                s.daemon_offline_short,
                rect(x + 112.0, y, x + w - right_reserved, y + 42.0),
                &self.renderer.font_small,
                p.text_secondary,
                false,
                false,
                true,
            );
        } else {
            let mut mx = x + 8.0;
            let avail = (w - right_reserved - 8.0).max(140.0);
            let chip_w = ((avail - (mons.len().saturating_sub(1) as f32 * 6.0))
                / mons.len().max(1) as f32)
                .clamp(112.0, 210.0);
            for (idx, m) in mons.iter().enumerate() {
                let mrc = rect(mx, y + 6.0, mx + chip_w, y + 36.0);
                let sel = self.selected_monitor == idx;
                self.renderer.fill_round_rect(
                    mrc,
                    6.0,
                    if sel { p.mint_soft } else { p.control_bg },
                );
                if sel {
                    self.renderer.stroke_round_rect(mrc, 6.0, p.accent, 1.3);
                }
                self.renderer
                    .fill_circle(mx + 12.0, y + 21.0, 3.8, state_color(&p, &m.state));
                let lbl = if m.is_primary {
                    format!("#{}* · {}×{} · {:.0}f", idx + 1, m.width, m.height, m.fps)
                } else {
                    format!("#{} · {}×{} · {:.0}f", idx + 1, m.width, m.height, m.fps)
                };
                self.renderer.draw_text(
                    &lbl,
                    rect(mx + 21.0, y + 6.0, mx + chip_w - 6.0, y + 36.0),
                    &self.renderer.font_small,
                    p.text_primary,
                    false,
                    false,
                    true,
                );
                self.hits.push(HitRegion {
                    rect: mrc,
                    action: Action::SelectMonitor(idx),
                });
                mx += chip_w + 6.0;
            }
        }

        // Compact 2-mode Multi-Monitor mini-segmented selector: Clone | Per-Screen
        let modes = [
            (s.mode_clone, MultiMonitorMode::Clone),
            (s.mode_indep, MultiMonitorMode::Independent),
        ];
        let mode_w = 72.0;
        let mode_gap = 4.0;
        let mode_start = x + w - 104.0 - (mode_w * 2.0 + mode_gap) - 6.0;
        for (i, (mlbl, mval)) in modes.iter().enumerate() {
            let bx = mode_start + i as f32 * (mode_w + mode_gap);
            let brc = rect(bx, y + 7.0, bx + mode_w, y + 35.0);
            let active = self.config.multi_monitor_mode == *mval;
            let hov = pt_in_rect(self.mouse_x, self.mouse_y, brc);
            if active {
                self.renderer.fill_round_rect_gradient(brc, 6.0, p.accent_start, p.accent_mid, p.accent_end);
                self.renderer.draw_text(
                    mlbl,
                    brc,
                    &self.renderer.font_caption,
                    p.accent_text,
                    true,
                    false,
                    true,
                );
            } else {
                self.renderer.fill_round_rect(
                    brc,
                    6.0,
                    if hov { p.card_hover } else { p.control_bg },
                );
                self.renderer
                    .stroke_round_rect(brc, 6.0, p.control_border, 0.9);
                self.renderer.draw_text(
                    mlbl,
                    brc,
                    &self.renderer.font_caption,
                    p.text_primary,
                    true,
                    false,
                    true,
                );
            }
            self.hits.push(HitRegion {
                rect: brc,
                action: Action::SetMultiMonitorMode(*mval),
            });
        }

        self.draw_button(
            rect(x + w - 104.0, y + 7.0, x + w - 8.0, y + 35.0),
            s.btn_import,
            true,
            Action::ImportVideo,
        );
        y += 50.0;

        let active_path = self.active_video_for_selected().to_string();
        let lib = self.config.library.clone();

        // Compact Active Wallpaper Actions Bar (Set Light / Set Dark / Eco Optimize) when a video is active
        if !active_path.is_empty() && !lib.is_empty() {
            let act_rc = rect(x, y, x + w, y + 34.0);
            self.renderer.fill_glass(act_rc, 7.0, p.card_bg, p.glass_rim);
            self.renderer
                .stroke_round_rect(act_rc, 7.0, p.card_border, 1.0);

            let active_name = Path::new(&active_path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&active_path);
            let meta = self
                .telemetry
                .as_ref()
                .and_then(|t| t.monitors.get(self.selected_monitor).or(t.monitors.first()))
                .map(|m| format!("{}  ({}×{} · {})", active_name, m.video_w, m.video_h, m.render_path))
                .unwrap_or_else(|| active_name.to_string());
            self.renderer.draw_text(
                &meta,
                rect(x + 12.0, y, x + w - 278.0, y + 34.0),
                &self.renderer.font_small,
                p.text_primary,
                false,
                false,
                true,
            );

            let is_day = !self.config.light_video_path.is_empty()
                && self.config.light_video_path.eq_ignore_ascii_case(&active_path);
            let is_night = !self.config.dark_video_path.is_empty()
                && self.config.dark_video_path.eq_ignore_ascii_case(&active_path);

            self.draw_button(
                rect(x + w - 270.0, y + 5.0, x + w - 190.0, y + 29.0),
                s.btn_set_day,
                is_day,
                Action::SetLightVideo(active_path.clone()),
            );
            self.draw_button(
                rect(x + w - 184.0, y + 5.0, x + w - 104.0, y + 29.0),
                s.btn_set_night,
                is_night,
                Action::SetDarkVideo(active_path.clone()),
            );
            self.draw_button(
                rect(x + w - 98.0, y + 5.0, x + w - 8.0, y + 29.0),
                if self.optimizing { "..." } else { s.btn_optimize_eco },
                false,
                Action::OptimizeActiveVideo(active_path.clone()),
            );
            y += 42.0;
        }

        // Named Wallpaper Video Groups Bar: create named groups, then check library videos in exact playback order (#1 -> #2 -> #3...)
        if !lib.is_empty() || !self.config.groups.is_empty() {
            let has_active_group = !self.config.active_group.is_empty()
                && self.config.active_group_ref().is_some();

            // Pre-measure auto-wrapping group tabs row (Single + user groups + "+ New")
            let tab_start_x = x + 68.0;
            let tab_max_x = x + w - 10.0;
            let mut tab_items: Vec<(String, Action, bool, bool)> = Vec::new();
            tab_items.push((
                s.lbl_group_single.to_string(),
                Action::SelectGroup(String::new()),
                !has_active_group,
                false,
            ));
            for g in &self.config.groups {
                tab_items.push((
                    format!("{} ({})", g.name, g.videos.len()),
                    Action::SelectGroup(g.name.clone()),
                    has_active_group && self.config.active_group == g.name,
                    false,
                ));
            }
            tab_items.push((
                s.btn_group_new.to_string(),
                Action::CreateGroup,
                false,
                true,
            ));

            let mut tab_rows = 1usize;
            let mut measure_x = tab_start_x;
            for (lbl, _, _, _) in &tab_items {
                let cw = (lbl.chars().count() as f32 * 8.4 + 22.0).clamp(58.0, 148.0);
                if measure_x > tab_start_x && measure_x + cw > tab_max_x {
                    measure_x = tab_start_x;
                    tab_rows += 1;
                }
                measure_x += cw + 6.0;
            }

            let tabs_h = 10.0 + tab_rows as f32 * 28.0 + 2.0;
            let grp_h = if has_active_group {
                tabs_h + 34.0 + 34.0 + 28.0
            } else {
                tabs_h
            };
            let grp_rc = rect(x, y, x + w, y + grp_h);
            self.renderer.fill_glass(grp_rc, 8.0, p.card_bg, p.glass_rim);
            self.renderer.stroke_round_rect(
                grp_rc,
                8.0,
                if self.editing_group && has_active_group {
                    p.mint_border
                } else {
                    p.card_border
                },
                if self.editing_group && has_active_group {
                    1.4
                } else {
                    1.0
                },
            );

            // Row 1: "视频组" label + Single + named group chips + "+ 新建组"
            self.renderer.draw_text(
                s.lbl_group_bar,
                rect(x + 12.0, y + 4.0, x + 66.0, y + 32.0),
                &self.renderer.font_body_semi,
                p.text_primary,
                false,
                false,
                true,
            );

            let mut cx_tab = tab_start_x;
            let mut cy_tab = y + 6.0;
            for (lbl, act, is_sel, is_new) in tab_items {
                let cw = (lbl.chars().count() as f32 * 8.4 + 22.0).clamp(58.0, 148.0);
                if cx_tab > tab_start_x && cx_tab + cw > tab_max_x {
                    cx_tab = tab_start_x;
                    cy_tab += 28.0;
                }
                let brc = rect(cx_tab, cy_tab, cx_tab + cw, cy_tab + 23.0);
                let hov = pt_in_rect(self.mouse_x, self.mouse_y, brc);
                if is_sel {
                    self.renderer.fill_round_rect_gradient(brc, 6.0, p.accent_start, p.accent_mid, p.accent_end);
                    self.renderer.draw_text(
                        &lbl,
                        brc,
                        &self.renderer.font_caption,
                        p.accent_text,
                        true,
                        false,
                        true,
                    );
                } else if is_new {
                    self.renderer.fill_round_rect(
                        brc,
                        6.0,
                        if hov {
                            p.mint_soft
                        } else {
                            p.mint_soft
                        },
                    );
                    self.renderer
                        .stroke_round_rect(brc, 6.0, p.mint_border, 1.0);
                    self.renderer.draw_text(
                        &lbl,
                        brc,
                        &self.renderer.font_caption,
                        p.mint_text,

                        true,
                        false,
                        true,
                    );
                } else {
                    self.renderer.fill_round_rect(
                        brc,
                        6.0,
                        if hov { p.card_hover } else { p.control_bg },
                    );
                    self.renderer
                        .stroke_round_rect(brc, 6.0, p.control_border, 0.9);
                    self.renderer.draw_text(
                        &lbl,
                        brc,
                        &self.renderer.font_caption,
                        p.text_primary,
                        true,
                        false,
                        true,
                    );
                }
                self.hits.push(HitRegion {
                    rect: brc,
                    action: act,
                });
                cx_tab += cw + 6.0;
            }

            if has_active_group {
                let r2y = y + tabs_h;
                self.draw_divider(x, r2y, w);

                // Row 2: Order mode (Sequential Loop / Random Shuffle) + Edit-Check / Play / Next / Clear / Delete Group
                let order_opts = [
                    (s.opt_order_seq, PlaylistOrder::Sequential),
                    (s.opt_order_rand, PlaylistOrder::Random),
                ];
                let mut ox = x + 10.0;
                let obw = 74.0;
                for (olbl, oval) in &order_opts {
                    let brc = rect(ox, r2y + 5.0, ox + obw, r2y + 29.0);
                    let active = self.config.playlist_order == *oval;
                    let hov = pt_in_rect(self.mouse_x, self.mouse_y, brc);
                    if active {
                        self.renderer.fill_round_rect_gradient(brc, 6.0, p.accent_start, p.accent_mid, p.accent_end);
                        self.renderer.draw_text(
                            olbl,
                            brc,
                            &self.renderer.font_caption,
                            p.accent_text,
                            true,
                            false,
                            true,
                        );
                    } else {
                        self.renderer.fill_round_rect(
                            brc,
                            6.0,
                            if hov { p.card_hover } else { p.control_bg },
                        );
                        self.renderer
                            .stroke_round_rect(brc, 6.0, p.control_border, 0.9);
                        self.renderer.draw_text(
                            olbl,
                            brc,
                            &self.renderer.font_caption,
                            p.text_primary,
                            true,
                            false,
                            true,
                        );
                    }
                    self.hits.push(HitRegion {
                        rect: brc,
                        action: Action::SetPlaylistOrder(*oval),
                    });
                    ox += obw + 5.0;
                }

                let del_w = 48.0;
                let clr_w = 48.0;
                let next_w = 66.0;
                let play_w = 74.0;
                let edit_w = 80.0;
                let del_l = x + w - 8.0 - del_w;
                let clr_l = del_l - 4.0 - clr_w;
                let next_l = clr_l - 4.0 - next_w;
                let play_l = next_l - 4.0 - play_w;
                let edit_l = play_l - 4.0 - edit_w;

                // Edit/Pick-order toggle button (highlighted teal when actively checking videos in order)
                let edit_rc = rect(edit_l, r2y + 5.0, edit_l + edit_w, r2y + 29.0);
                let edit_hov = pt_in_rect(self.mouse_x, self.mouse_y, edit_rc);
                if self.editing_group {
                    if edit_hov {
                        self.renderer.fill_round_rect_gradient(
                            edit_rc,
                            6.0,
                            p.accent_hover_start,
                            p.accent_hover_mid,
                            p.accent_hover_end,
                        );
                    } else {
                        self.renderer.fill_round_rect_gradient(
                            edit_rc,
                            6.0,
                            p.mint_start,
                            p.mint_mid,
                            p.mint_end,
                        );
                    }
                    self.renderer.draw_text(
                        s.btn_group_done,
                        edit_rc,
                        &self.renderer.font_caption,
                        p.mint_on_fill,
                        true,
                        false,
                        true,
                    );
                } else {
                    self.renderer.fill_round_rect(
                        edit_rc,
                        6.0,
                        if edit_hov { p.card_hover } else { p.control_bg },
                    );
                    self.renderer
                        .stroke_round_rect(edit_rc, 6.0, p.control_border, 0.9);
                    self.renderer.draw_text(
                        s.btn_group_edit,
                        edit_rc,
                        &self.renderer.font_caption,
                        p.text_primary,
                        true,
                        false,
                        true,
                    );
                }
                self.hits.push(HitRegion {
                    rect: edit_rc,
                    action: Action::ToggleGroupEditMode,
                });

                self.draw_button(
                    rect(play_l, r2y + 5.0, play_l + play_w, r2y + 29.0),
                    s.btn_group_play,
                    !self.editing_group,
                    Action::PlayActiveGroup,
                );
                self.draw_button(
                    rect(next_l, r2y + 5.0, next_l + next_w, r2y + 29.0),
                    s.btn_next_now,
                    false,
                    Action::NextInGroup,
                );
                self.draw_button(
                    rect(clr_l, r2y + 5.0, clr_l + clr_w, r2y + 29.0),
                    s.btn_group_clear,
                    false,
                    Action::ClearActiveGroup,
                );

                // Delete group button (subtle danger tint)
                let del_rc = rect(del_l, r2y + 5.0, del_l + del_w, r2y + 29.0);
                let del_hov = pt_in_rect(self.mouse_x, self.mouse_y, del_rc);
                self.renderer.fill_round_rect(
                    del_rc,
                    6.0,
                    if del_hov {
                        rgba(220, 38, 38, 0.22)
                    } else {
                        p.control_bg
                    },
                );
                self.renderer
                    .stroke_round_rect(del_rc, 6.0, p.control_border, 0.9);
                self.renderer.draw_text(
                    s.btn_group_delete,
                    del_rc,
                    &self.renderer.font_caption,
                    p.danger,
                    true,
                    false,
                    true,
                );
                self.hits.push(HitRegion {
                    rect: del_rc,
                    action: Action::DeleteActiveGroup,
                });

                // Row 3: Switch trigger pills (Off / On End / 5m / 15m / 30m / 60m / On Boot)
                let r3y = r2y + 34.0;
                self.draw_divider(x, r3y, w);
                self.renderer.draw_text(
                    s.lbl_group_trigger,
                    rect(x + 12.0, r3y, x + 110.0, r3y + 34.0),
                    &self.renderer.font_small,
                    p.text_secondary,
                    false,
                    false,
                    true,
                );
                let triggers = [
                    (s.opt_off, 0u32),
                    (s.opt_on_video_end, PLAYLIST_ON_VIDEO_END),
                    ("5m", 5u32),
                    ("15m", 15u32),
                    ("30m", 30u32),
                    ("60m", 60u32),
                    (s.opt_on_boot, PLAYLIST_ON_BOOT),
                ];
                let gap_t = 4.0;
                let t_bw = ((w - 122.0 - gap_t * (triggers.len() - 1) as f32)
                    / triggers.len() as f32)
                    .clamp(46.0, 74.0);
                let total_tw =
                    t_bw * triggers.len() as f32 + gap_t * (triggers.len() - 1) as f32;
                let mut tx = x + w - 8.0 - total_tw;
                for (tlbl, tval) in &triggers {
                    let brc = rect(tx, r3y + 5.0, tx + t_bw, r3y + 29.0);
                    let active = self.config.playlist_interval_mins == *tval;
                    let hov = pt_in_rect(self.mouse_x, self.mouse_y, brc);
                    if active {
                        self.renderer.fill_round_rect_gradient(brc, 6.0, p.accent_start, p.accent_mid, p.accent_end);
                        self.renderer.draw_text(
                            tlbl,
                            brc,
                            &self.renderer.font_caption,
                            p.accent_text,
                            true,
                            false,
                            true,
                        );
                    } else {
                        self.renderer.fill_round_rect(
                            brc,
                            6.0,
                            if hov { p.card_hover } else { p.control_bg },
                        );
                        self.renderer
                            .stroke_round_rect(brc, 6.0, p.control_border, 0.9);
                        self.renderer.draw_text(
                            tlbl,
                            brc,
                            &self.renderer.font_caption,
                            p.text_primary,
                            true,
                            false,
                            true,
                        );
                    }
                    self.hits.push(HitRegion {
                        rect: brc,
                        action: Action::SetPlaylistInterval(*tval),
                    });
                    tx += t_bw + gap_t;
                }

                // Row 4: Exact checked playback sequence preview (or interactive pick-order hint)
                let r4y = r3y + 34.0;
                self.draw_divider(x, r4y, w);
                let group_videos = self
                    .config
                    .active_group_ref()
                    .map(|g| g.videos.clone())
                    .unwrap_or_default();
                let (strip_text, strip_color) = if group_videos.is_empty() {
                    (
                        s.tip_group_pick_order.to_string(),
                        p.mint_text,

                    )
                } else {
                    let parts: Vec<String> = group_videos
                        .iter()
                        .enumerate()
                        .map(|(idx, vp)| {
                            let name = Path::new(vp)
                                .file_stem()
                                .and_then(|n| n.to_str())
                                .unwrap_or(vp);
                            format!("#{} {}", idx + 1, name)
                        })
                        .collect();
                    let prefix = if self.config.playlist_order == PlaylistOrder::Random {
                        format!("🎲 {}", s.lbl_group_seq_prefix)
                    } else {
                        s.lbl_group_seq_prefix.to_string()
                    };
                    (
                        format!("{}{}", prefix, parts.join("  →  ")),
                        if self.editing_group {
                            p.mint_text

                        } else {
                            p.text_secondary
                        },
                    )
                };
                self.renderer.draw_text(
                    &strip_text,
                    rect(x + 12.0, r4y, x + w - 12.0, r4y + 28.0),
                    &self.renderer.font_small,
                    strip_color,
                    false,
                    false,
                    true,
                );
            }

            y += grp_h + 10.0;
        }

        if lib.is_empty() {
            // First-run 3-step onboarding dropzone
            let card = rect(x, y, x + w, y + 216.0);
            self.renderer.fill_glass(card, 10.0, p.card_bg, p.glass_rim);
            self.renderer
                .stroke_round_rect(card, 10.0, p.control_border, 1.2);
            self.renderer.draw_text(
                s.onboard_title,
                rect(x + 20.0, y + 20.0, x + w - 20.0, y + 46.0),
                &self.renderer.font_title,
                p.text_primary,
                true,
                false,
                true,
            );
            self.renderer.draw_text(
                s.onboard_subtitle,
                rect(x + 20.0, y + 48.0, x + w - 20.0, y + 70.0),
                &self.renderer.font_body,
                p.text_secondary,
                true,
                false,
                true,
            );

            let steps = [
                (s.onboard_step1_t, s.onboard_step1_d),
                (s.onboard_step2_t, s.onboard_step2_d),
                (s.onboard_step3_t, s.onboard_step3_d),
            ];
            let sg = 10.0;
            let sw = (w - 40.0 - sg * 2.0) / 3.0;
            for (i, (st, sd)) in steps.iter().enumerate() {
                let sx = x + 20.0 + i as f32 * (sw + sg);
                let src = rect(sx, y + 84.0, sx + sw, y + 144.0);
                self.renderer.fill_round_rect(src, 8.0, p.control_bg);
                self.renderer.draw_text(
                    st,
                    rect(sx + 10.0, y + 92.0, sx + sw - 10.0, y + 114.0),
                    &self.renderer.font_body_semi,
                    p.text_primary,
                    true,
                    false,
                    true,
                );
                self.renderer.draw_text(
                    sd,
                    rect(sx + 10.0, y + 116.0, sx + sw - 10.0, y + 136.0),
                    &self.renderer.font_small,
                    p.text_secondary,
                    true,
                    false,
                    true,
                );
            }

            let cta_w = 186.0;
            self.draw_button(
                rect(
                    x + (w - cta_w) * 0.5,
                    y + 162.0,
                    x + (w + cta_w) * 0.5,
                    y + 196.0,
                ),
                s.btn_pick_first,
                true,
                Action::ImportVideo,
            );
            y += 226.0;
        } else {
            // Compact 3-column 16:9 gallery with bottom dark scrim + Active / Day / Night badges
            let cols = if w >= 540.0 { 3 } else { 2 };
            let gap = 10.0;
            let card_w = (w - gap * (cols - 1) as f32) / cols as f32;
            let card_h = (card_w * 9.0 / 16.0).round();

            for (i, path) in lib.iter().enumerate() {
                let col = i % cols;
                let row = i / cols;
                let cx = x + col as f32 * (card_w + gap);
                let cy = y + row as f32 * (card_h + gap);
                let crc = rect(cx, cy, cx + card_w, cy + card_h);
                let is_active = !active_path.is_empty() && active_path.eq_ignore_ascii_case(path);
                let has_active_group = !self.config.active_group.is_empty()
                    && self.config.active_group_ref().is_some();
                let group_order = if has_active_group {
                    self.config.active_group_video_order(path)
                } else {
                    None
                };
                let is_missing = self.missing_paths.contains(path);
                let is_day = !self.config.light_video_path.is_empty()
                    && self.config.light_video_path.eq_ignore_ascii_case(path);
                let is_night = !self.config.dark_video_path.is_empty()
                    && self.config.dark_video_path.eq_ignore_ascii_case(path);
                let hovered = pt_in_rect(self.mouse_x, self.mouse_y, crc);

                let inner = rect(cx + 1.5, cy + 1.5, cx + card_w - 1.5, cy + card_h - 1.5);
                let mut drew_thumb = false;
                if is_missing {
                    self.renderer
                        .fill_round_rect(inner, 7.5, rgba(220, 38, 38, if p.dark { 0.14 } else { 0.09 }));
                    self.renderer.draw_text(
                        s.badge_missing,
                        rect(inner.left + 8.0, inner.top + 8.0, inner.right - 8.0, inner.bottom - 26.0),
                        &self.renderer.font_body_semi,
                        p.danger,
                        true,
                        false,
                        true,
                    );
                } else if self.renderer.draw_thumbnail_rounded(path, inner, 7.5, hovered) {
                    drew_thumb = true;
                } else {
                    self.renderer.fill_glass(inner, 7.5, p.card_bg, p.glass_rim);
                    self.renderer.draw_text(
                        s.loading_thumb,
                        inner,
                        &self.renderer.font_small,
                        p.text_secondary,
                        true,
                        false,
                        true,
                    );
                }

                // Fallback bottom scrim only when thumbnail bitmap isn't loaded yet
                if !drew_thumb {
                    let scrim = rect(cx + 2.0, cy + card_h - 28.0, cx + card_w - 2.0, cy + card_h - 2.0);
                    self.renderer.fill_round_rect(
                        scrim,
                        5.0,
                        rgba(6, 16, 30, if hovered { 0.80 } else { 0.66 }),
                    );
                }

                let fname = Path::new(path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(path);
                self.renderer.draw_text(
                    fname,
                    rect(cx + 8.0, cy + card_h - 27.0, cx + card_w - 28.0, cy + card_h - 3.0),
                    &self.renderer.font_small,
                    rgba(248, 250, 252, 0.96),
                    false,
                    false,
                    true,
                );

                // Top-left status & Day/Night badges
                let mut bx = cx + 8.0;
                if is_active {
                    let bw = 48.0;
                    let badge = rect(bx, cy + 8.0, bx + bw, cy + 25.0);
                    self.renderer.fill_round_rect_gradient(badge, 4.0, p.accent_start, p.accent_mid, p.accent_end);
                    self.renderer.draw_text(
                        s.badge_active,
                        badge,
                        &self.renderer.font_caption,
                        p.accent_text,
                        true,
                        false,
                        true,
                    );
                    bx += bw + 4.0;
                }
                if is_day {
                    let bw = 34.0;
                    let badge = rect(bx, cy + 8.0, bx + bw, cy + 25.0);
                    self.renderer
                        .fill_round_rect(badge, 4.0, rgba(245, 158, 11, 0.92));
                    self.renderer.draw_text(
                        s.badge_day,
                        badge,
                        &self.renderer.font_caption,
                        rgba(15, 23, 42, 1.0),
                        true,
                        false,
                        true,
                    );
                    bx += bw + 4.0;
                }
                if is_night {
                    let bw = 38.0;
                    let badge = rect(bx, cy + 8.0, bx + bw, cy + 25.0);
                    self.renderer
                        .fill_round_rect(badge, 4.0, rgba(99, 102, 241, 0.92));
                    self.renderer.draw_text(
                        s.badge_night,
                        badge,
                        &self.renderer.font_caption,
                        rgba(248, 250, 252, 1.0),
                        true,
                        false,
                        true,
                    );
                }

                if is_active && !is_missing {
                    let glow_rc = rect(crc.left - 1.5, crc.top - 1.5, crc.right + 1.5, crc.bottom + 1.5);
                    self.renderer.stroke_round_rect(
                        glow_rc,
                        9.5,
                        D2D1_COLOR_F {
                            a: if p.dark { 0.28 } else { 0.22 },
                            ..p.accent_end
                        },
                        2.5,
                    );
                }
                self.renderer.stroke_round_rect(
                    crc,
                    8.5,
                    if is_missing {
                        p.danger
                    } else if self.editing_group && group_order.is_some() {
                        p.mint_border
                    } else if is_active {
                        p.accent
                    } else if group_order.is_some() {
                        p.mint_border
                    } else if hovered {
                        p.control_border
                    } else {
                        p.card_border
                    },
                    if is_active || is_missing || group_order.is_some() {
                        2.0
                    } else {
                        1.0
                    },
                );

                // In group-pick mode, clicking anywhere on a library card checks/unchecks it in exact order!
                self.hits.push(HitRegion {
                    rect: crc,
                    action: if self.editing_group && has_active_group {
                        Action::ToggleVideoInActiveGroup(path.clone())
                    } else {
                        Action::ApplyVideo(path.clone())
                    },
                });

                // Top-right ordered check badge (`✓ #1`, `✓ #2`, `✓ #3` / `○ 勾选`) when a named group is active
                if has_active_group {
                    let grp_rc = rect(cx + card_w - 58.0, cy + 7.0, cx + card_w - 7.0, cy + 26.0);
                    let grp_hov = pt_in_rect(self.mouse_x, self.mouse_y, grp_rc);
                    if let Some(ord) = group_order {
                        let lbl = format!("✓ #{}", ord);
                        if grp_hov {
                            self.renderer.fill_round_rect_gradient(
                                grp_rc,
                                5.0,
                                p.accent_hover_start,
                                p.accent_hover_mid,
                                p.accent_hover_end,
                            );
                        } else {
                            self.renderer.fill_round_rect_gradient(
                                grp_rc,
                                5.0,
                                p.mint_start,
                                p.mint_mid,
                                p.mint_end,
                            );
                        }
                        self.renderer.draw_text(
                            &lbl,
                            grp_rc,
                            &self.renderer.font_caption,
                            p.mint_on_fill,
                            true,
                            false,
                            true,
                        );
                    } else if self.editing_group || hovered || grp_hov {
                        if grp_hov {
                            self.renderer.fill_round_rect_gradient(
                                grp_rc,
                                5.0,
                                p.accent_start,
                                p.accent_mid,
                                p.accent_end,
                            );
                        } else {
                            self.renderer.fill_round_rect(
                                grp_rc,
                                5.0,
                                rgba(20, 14, 22, 0.78),
                            );
                        }
                        self.renderer.draw_text(
                            s.btn_group_pick,
                            grp_rc,
                            &self.renderer.font_caption,
                            if grp_hov {
                                p.accent_text
                            } else {
                                rgba(254, 248, 243, 0.95)
                            },
                            true,
                            false,
                            true,
                        );
                    }
                    self.hits.push(HitRegion {
                        rect: grp_rc,
                        action: Action::ToggleVideoInActiveGroup(path.clone()),
                    });
                }

                // Subtle hover delete button on bottom-right scrim (hidden while picking group order to avoid misclicks)
                if !(self.editing_group && has_active_group) {
                    let del_rc = rect(
                        cx + card_w - 24.0,
                        cy + card_h - 24.0,
                        cx + card_w - 6.0,
                        cy + card_h - 6.0,
                    );
                    if hovered || pt_in_rect(self.mouse_x, self.mouse_y, del_rc) {
                        if pt_in_rect(self.mouse_x, self.mouse_y, del_rc) {
                            self.renderer
                                .fill_round_rect(del_rc, 4.0, rgba(248, 113, 113, 0.35));
                        }
                        self.renderer.draw_text(
                            "×",
                            del_rc,
                            &self.renderer.font_body_semi,
                            rgba(248, 250, 252, 0.9),
                            true,
                            false,
                            true,
                        );
                    }
                    self.hits.push(HitRegion {
                        rect: del_rc,
                        action: Action::RemoveLibraryVideo(path.clone()),
                    });
                }
            }

            let rows = (lib.len() + cols - 1) / cols;
            y += rows as f32 * (card_h + gap) + 4.0;
            let missing_n = self.missing_paths.len();
            if missing_n > 0 {
                let clean_lbl = format!("{} ({})", s.btn_clean_missing, missing_n);
                self.renderer.draw_text(
                    s.tip_drag_drop,
                    rect(x, y, x + w - 134.0, y + 24.0),
                    &self.renderer.font_small,
                    p.text_secondary,
                    false,
                    false,
                    true,
                );
                self.draw_button(
                    rect(x + w - 126.0, y, x + w, y + 24.0),
                    &clean_lbl,
                    false,
                    Action::CleanMissingVideos,
                );
                y += 28.0;
            } else {
                self.renderer.draw_text(
                    s.tip_drag_drop,
                    rect(x, y, x + w, y + 20.0),
                    &self.renderer.font_small,
                    p.text_secondary,
                    false,
                    false,
                    true,
                );
                y += 22.0;
            }
        }

        y
    }

    /// Playback, Color, Pacing, Occlusion, Anti-Flash, Battery, Day/Night, Playlist & App Rules.
    fn draw_eco_playback_page(&mut self, x: f32, mut y: f32, w: f32) -> f32 {
        let s = tr(self.lang);
        let row_h = 40.0;

        // Section 1: Display, Color & Pacing (4 rows)
        y = self.draw_section_label(x, y, w, s.sec_playback);
        let grp1 = rect(x, y, x + w, y + row_h * 4.0);
        self.renderer.fill_glass(grp1, 9.0, self.palette.card_bg, self.palette.glass_rim);
        self.renderer
            .stroke_round_rect(grp1, 9.0, self.palette.card_border, 1.0);

        self.draw_inline_segmented(
            x,
            y,
            w,
            s.lbl_scale,
            s.sub_scale,
            &[
                (s.opt_cover, ScaleMode::Cover),
                (s.opt_contain, ScaleMode::Contain),
                (s.opt_stretch, ScaleMode::Stretch),
            ],
            self.config.scale_mode,
            Action::SetScaleMode,
        );
        self.draw_divider(x, y + row_h, w);

        self.draw_inline_segmented(
            x,
            y + row_h,
            w,
            s.lbl_fps,
            s.sub_fps,
            &[
                ("24", 24u32),
                (s.opt_fps_rec, 30u32),
                ("60", 60u32),
                (s.opt_fps_native, 0u32),
            ],
            self.config.fps_cap,
            Action::SetFpsCap,
        );
        self.draw_divider(x, y + row_h * 2.0, w);

        self.draw_inline_segmented(
            x,
            y + row_h * 2.0,
            w,
            s.lbl_speed,
            s.sub_speed,
            &[
                ("0.5x", 50u32),
                ("0.75x", 75u32),
                ("1.0x", 100u32),
                ("1.25x", 125u32),
            ],
            self.config.speed_percent,
            Action::SetSpeedPercent,
        );
        self.draw_divider(x, y + row_h * 3.0, w);

        self.draw_inline_segmented(
            x,
            y + row_h * 3.0,
            w,
            s.lbl_dim,
            s.sub_dim,
            &[
                ("0%", 0u8),
                ("15%", 15u8),
                ("30%", 30u8),
                ("45%", 45u8),
                ("60%", 60u8),
            ],
            self.config.dim_percent,
            Action::SetDimPercent,
        );
        y += row_h * 4.0 + 10.0;

        // Section 2: Occlusion Hibernate, Anti-Flash & Hotkeys (4 rows)
        y = self.draw_section_label(x, y, w, s.sec_occlusion);
        let grp2 = rect(x, y, x + w, y + row_h * 4.0);
        self.renderer.fill_glass(grp2, 9.0, self.palette.card_bg, self.palette.glass_rim);
        self.renderer
            .stroke_round_rect(grp2, 9.0, self.palette.card_border, 1.0);

        self.draw_inline_segmented(
            x,
            y,
            w,
            s.lbl_occ,
            s.sub_occ,
            &[
                (s.opt_occ_smart, OcclusionMode::SmartPerMonitor),
                (s.opt_occ_max, OcclusionMode::MaximizedOnly),
                (s.opt_off, OcclusionMode::Never),
            ],
            self.config.occlusion_mode,
            Action::SetOcclusionMode,
        );
        self.draw_divider(x, y + row_h, w);

        self.draw_inline_segmented(
            x,
            y + row_h,
            w,
            s.lbl_hib_delay,
            s.sub_hib_delay,
            &[
                ("5s", 5u32),
                ("15s", 15u32),
                ("30s", 30u32),
                ("60s", 60u32),
                (s.opt_off, 0u32),
            ],
            self.config.hibernate_delay_secs,
            Action::SetHibernateDelay,
        );
        self.draw_divider(x, y + row_h * 2.0, w);

        self.draw_paired_toggles(
            x,
            y + row_h * 2.0,
            w,
            (
                s.tog_fs_hibernate,
                self.config.hibernate_on_fullscreen,
                Action::ToggleHibernateFullscreen,
            ),
            (
                s.tog_battery_saver,
                self.config.pause_on_battery_saver,
                Action::TogglePauseBatterySaver,
            ),
        );
        self.draw_divider(x, y + row_h * 3.0, w);

        self.draw_paired_toggles(
            x,
            y + row_h * 3.0,
            w,
            (
                s.tog_static_sync,
                self.config.sync_static_wallpaper,
                Action::ToggleSyncStatic,
            ),
            (
                s.tog_hotkeys,
                self.config.hotkeys_enabled,
                Action::ToggleHotkeys,
            ),
        );
        y += row_h * 4.0 + 10.0;

        // Section 3: Battery, Day/Night & Playlist Group (5 rows)
        y = self.draw_section_label(x, y, w, s.sec_laptop_auto);
        let grp3 = rect(x, y, x + w, y + row_h * 5.0);
        self.renderer.fill_glass(grp3, 9.0, self.palette.card_bg, self.palette.glass_rim);
        self.renderer
            .stroke_round_rect(grp3, 9.0, self.palette.card_border, 1.0);

        self.draw_inline_segmented(
            x,
            y,
            w,
            s.lbl_battery,
            s.sub_battery,
            &[
                (s.opt_bat_pause, BatteryPolicy::Pause),
                ("20 fps", BatteryPolicy::Fps20),
                ("24 fps", BatteryPolicy::Fps24),
                (s.opt_bat_keep, BatteryPolicy::Normal),
            ],
            self.config.battery_policy,
            Action::SetBatteryPolicy,
        );
        self.draw_divider(x, y + row_h, w);

        self.draw_inline_segmented(
            x,
            y + row_h,
            w,
            s.lbl_playlist,
            s.sub_playlist,
            &[
                (s.opt_off, 0u32),
                (s.opt_on_video_end, PLAYLIST_ON_VIDEO_END),
                ("5m", 5u32),
                ("15m", 15u32),
                ("30m", 30u32),
                ("60m", 60u32),
                (s.opt_on_boot, PLAYLIST_ON_BOOT),
            ],
            self.config.playlist_interval_mins,
            Action::SetPlaylistInterval,
        );
        self.draw_divider(x, y + row_h * 2.0, w);

        self.draw_inline_segmented(
            x,
            y + row_h * 2.0,
            w,
            s.lbl_playlist_order,
            s.sub_playlist_order,
            &[
                (s.opt_order_seq, PlaylistOrder::Sequential),
                (s.opt_order_rand, PlaylistOrder::Random),
            ],
            self.config.playlist_order,
            Action::SetPlaylistOrder,
        );
        self.draw_divider(x, y + row_h * 3.0, w);

        self.draw_paired_toggles(
            x,
            y + row_h * 3.0,
            w,
            (
                s.tog_prefer_igpu,
                self.config.prefer_igpu,
                Action::TogglePreferIgpu,
            ),
            (s.tog_eco_qos, self.config.eco_qos, Action::ToggleEcoQos),
        );
        self.draw_divider(x, y + row_h * 4.0, w);

        // Row 5: Win11 Light/Dark theme auto-switch toggle (left) + Day/Night summary (right)
        let r4y = y + row_h * 4.0;
        let p = self.palette;
        let mid = x + w * 0.56;
        let theme_rc = rect(x + 4.0, r4y + 2.0, mid - 4.0, r4y + row_h - 2.0);
        if pt_in_rect(self.mouse_x, self.mouse_y, theme_rc) {
            self.renderer.fill_round_rect(theme_rc, 6.0, p.nav_hover);
        }
        self.renderer.draw_text(
            s.tog_theme_switch,
            rect(x + 14.0, r4y + 2.0, mid - 56.0, r4y + row_h - 2.0),
            &self.renderer.font_body,
            p.text_primary,
            false,
            false,
            true,
        );
        self.draw_toggle_pill(mid - 50.0, r4y + 10.0, self.config.theme_auto_switch);
        self.hits.push(HitRegion {
            rect: theme_rc,
            action: Action::ToggleThemeAutoSwitch,
        });

        let day_ok = !self.config.light_video_path.is_empty();
        let night_ok = !self.config.dark_video_path.is_empty();
        let summary = format!(
            "{}: {}  ·  {}: {}",
            s.badge_day,
            if day_ok { "✓" } else { "—" },
            s.badge_night,
            if night_ok { "✓" } else { "—" }
        );
        self.renderer.draw_text(
            &summary,
            rect(mid + 10.0, r4y + 2.0, x + w - 14.0, r4y + row_h - 2.0),
            &self.renderer.font_small,
            p.text_secondary,
            false,
            true,
            true,
        );
        y += row_h * 5.0 + 10.0;

        // Section 4: Zero-INI Graphical Per-App Rules (Blacklist & Whitelist + Running Apps + .exe Picker)
        y = self.draw_section_label(x, y, w, s.sec_app_rules);

        let bl_chips = self.build_app_rule_chips(true);
        let wl_chips = self.build_app_rule_chips(false);
        let bl_h = measure_chip_flow_height(w - 28.0, &bl_chips);
        let wl_h = measure_chip_flow_height(w - 28.0, &wl_chips);
        let block1_h = 38.0 + bl_h + 10.0;
        let block2_h = 38.0 + wl_h + 10.0;
        let grp4_h = block1_h + block2_h;

        let grp4 = rect(x, y, x + w, y + grp4_h);
        self.renderer.fill_glass(grp4, 9.0, p.card_bg, p.glass_rim);
        self.renderer
            .stroke_round_rect(grp4, 9.0, p.card_border, 1.0);

        // Sub-block 1: Force-Hibernate Blacklist
        self.renderer.draw_text(
            s.lbl_blacklist,
            rect(x + 14.0, y + 6.0, x + w - 208.0, y + 22.0),
            &self.renderer.font_body_semi,
            p.text_primary,
            false,
            false,
            true,
        );
        self.renderer.draw_text(
            s.sub_blacklist,
            rect(x + 14.0, y + 21.0, x + w - 208.0, y + 36.0),
            &self.renderer.font_caption,
            p.text_secondary,
            false,
            false,
            true,
        );
        self.draw_button(
            rect(x + w - 200.0, y + 8.0, x + w - 110.0, y + 32.0),
            s.btn_pick_exe,
            false,
            Action::PickBlacklistExe,
        );
        let refresh_lbl = format!(
            "↻ {}",
            s.lbl_running_apps
                .trim_end_matches(':')
                .trim_end_matches('：')
                .trim()
        );
        self.draw_button(
            rect(x + w - 104.0, y + 8.0, x + w - 12.0, y + 32.0),
            &refresh_lbl,
            false,
            Action::RefreshRunningApps,
        );
        self.draw_chip_flow(x + 14.0, y + 40.0, w - 28.0, &bl_chips);

        // Divider between Blacklist & Whitelist
        let mid_y = y + block1_h;
        self.draw_divider(x, mid_y, w);

        // Sub-block 2: Ignore-Occlusion Whitelist
        self.renderer.draw_text(
            s.lbl_whitelist,
            rect(x + 14.0, mid_y + 6.0, x + w - 110.0, mid_y + 22.0),
            &self.renderer.font_body_semi,
            p.text_primary,
            false,
            false,
            true,
        );
        self.renderer.draw_text(
            s.sub_whitelist,
            rect(x + 14.0, mid_y + 21.0, x + w - 110.0, mid_y + 36.0),
            &self.renderer.font_caption,
            p.text_secondary,
            false,
            false,
            true,
        );
        self.draw_button(
            rect(x + w - 100.0, mid_y + 8.0, x + w - 12.0, mid_y + 32.0),
            s.btn_pick_exe,
            false,
            Action::PickWhitelistExe,
        );
        self.draw_chip_flow(x + 14.0, mid_y + 40.0, w - 28.0, &wl_chips);

        y += grp4_h + 10.0;
        y
    }

    fn build_app_rule_chips(&self, is_blacklist: bool) -> Vec<(String, bool, Action)> {
        let mut out: Vec<(String, bool, Action)> = Vec::new();
        let active_list = if is_blacklist {
            &self.config.force_hibernate_apps
        } else {
            &self.config.ignore_occlusion_apps
        };
        let make_act = |name: String| -> Action {
            if is_blacklist {
                Action::ToggleForceHibernateApp(name)
            } else {
                Action::ToggleIgnoreOcclusionApp(name)
            }
        };

        for app in active_list {
            let short = app.strip_suffix(".exe").unwrap_or(app);
            out.push((format!("{} ×", short), true, make_act(app.clone())));
        }

        let mut suggestions: Vec<String> = Vec::new();
        if is_blacklist {
            for preset in ["blender.exe", "obs64.exe", "davinciresolve.exe"] {
                if !active_list.iter().any(|a| a.eq_ignore_ascii_case(preset)) {
                    suggestions.push(preset.to_string());
                }
            }
        }
        for run in &self.running_apps {
            if !active_list.iter().any(|a| a.eq_ignore_ascii_case(run))
                && !suggestions.iter().any(|s| s.eq_ignore_ascii_case(run))
            {
                suggestions.push(run.clone());
            }
        }

        for sug in suggestions.into_iter().take(6) {
            let short = sug.strip_suffix(".exe").unwrap_or(&sug);
            out.push((format!("+ {}", short), false, make_act(sug)));
        }
        out
    }

    fn draw_chip_flow(
        &mut self,
        x: f32,
        y: f32,
        max_w: f32,
        chips: &[(String, bool, Action)],
    ) {
        let mut cx = x;
        let mut cy = y;
        let chip_h = 22.0;
        let gap_x = 6.0;
        let gap_y = 6.0;

        for (label, active, action) in chips {
            let cw = chip_width_dip(label);
            if cx > x && cx + cw > x + max_w {
                cx = x;
                cy += chip_h + gap_y;
            }
            let crc = rect(cx, cy, cx + cw, cy + chip_h);
            self.draw_button(crc, label, *active, action.clone());
            cx += cw + gap_x;
        }
    }

    /// Compact System, Language Switcher, Installation Management & Live Hardware Diagnostics tab.
    fn draw_system_diag_page(&mut self, x: f32, mut y: f32, w: f32) -> f32 {
        let p = self.palette;
        let s = tr(self.lang);

        // 4-column single-row live telemetry KPI strip
        y = self.draw_section_label(x, y, w, s.sec_telemetry);
        if let Some(tele) = self.telemetry.clone() {
            let gap = 8.0;
            let kw = (w - gap * 3.0) / 4.0;
            let kh = 54.0;
            let kpis = [
                (
                    s.kpi_mem,
                    format!("{:.1} MB", tele.working_set_mb),
                    if tele.eco_qos_active {
                        s.sub_eco_on
                    } else {
                        s.sub_eco_off
                    },
                ),
                (
                    s.kpi_gpu,
                    short_gpu_name(&tele.adapter_name),
                    if tele.is_low_power_gpu {
                        s.sub_igpu
                    } else {
                        s.sub_dgpu
                    },
                ),
                (
                    s.kpi_topo,
                    if tele.topology.contains("24H2") {
                        "24H2+ Raised".to_string()
                    } else {
                        tele.topology.clone()
                    },
                    s.sub_auto_heal,
                ),
                (
                    s.kpi_power,
                    if tele.on_battery {
                        if tele.battery_saver {
                            s.pwr_bat_saver
                        } else {
                            s.pwr_bat
                        }
                    } else {
                        s.pwr_ac
                    }
                    .to_string(),
                    s.sub_no_1ms,
                ),
            ];

            for (i, (lbl, val, sub)) in kpis.iter().enumerate() {
                let kx = x + i as f32 * (kw + gap);
                let krc = rect(kx, y, kx + kw, y + kh);
                self.renderer.fill_glass(krc, 8.0, p.card_bg, p.glass_rim);
                self.renderer
                    .stroke_round_rect(krc, 8.0, p.card_border, 1.0);
                self.renderer.draw_text(
                    lbl,
                    rect(kx + 10.0, y + 4.0, kx + kw - 8.0, y + 18.0),
                    &self.renderer.font_caption,
                    p.text_secondary,
                    false,
                    false,
                    true,
                );
                self.renderer.draw_text(
                    val,
                    rect(kx + 10.0, y + 18.0, kx + kw - 8.0, y + 36.0),
                    &self.renderer.font_body_semi,
                    p.text_primary,
                    false,
                    false,
                    true,
                );
                self.renderer.draw_text(
                    sub,
                    rect(kx + 10.0, y + 36.0, kx + kw - 8.0, y + 50.0),
                    &self.renderer.font_caption,
                    p.text_secondary,
                    false,
                    false,
                    true,
                );
            }
            y += kh + 10.0;

            for (i, m) in tele.monitors.iter().enumerate() {
                let mrc = rect(x, y, x + w, y + 48.0);
                self.renderer.fill_glass(mrc, 8.0, p.card_bg, p.glass_rim);
                self.renderer
                    .stroke_round_rect(mrc, 8.0, p.card_border, 1.0);
                self.renderer
                    .fill_circle(x + 14.0, y + 16.0, 4.0, state_color(&p, &m.state));

                let hw = if m.state == "Hibernated" || m.state == "NoVideo" {
                    s.state_sleeping
                } else if m.hw_decode {
                    s.hw_decode_ok
                } else {
                    s.sw_decode_warn
                };
                let l1 = format!(
                    "#{} ({}×{})  ·  {}  ·  {}  ·  {}  ·  {:.1} fps",
                    i + 1,
                    m.width,
                    m.height,
                    m.state,
                    m.render_path,
                    hw,
                    m.fps
                );
                self.renderer.draw_text(
                    &l1,
                    rect(x + 24.0, y + 6.0, x + w - 12.0, y + 25.0),
                    &self.renderer.font_body_semi,
                    p.text_primary,
                    false,
                    false,
                    true,
                );
                let src_line = if m.video_path.is_empty() {
                    s.no_video_selected.to_string()
                } else {
                    format!("{}×{}  ·  {}", m.video_w, m.video_h, m.video_path)
                };
                self.renderer.draw_text(
                    &src_line,
                    rect(x + 24.0, y + 25.0, x + w - 12.0, y + 43.0),
                    &self.renderer.font_small,
                    p.text_secondary,
                    false,
                    false,
                    true,
                );
                y += 54.0;
            }
        } else {
            let empty = rect(x, y, x + w, y + 44.0);
            self.renderer.fill_glass(empty, 8.0, p.card_bg, p.glass_rim);
            self.renderer
                .stroke_round_rect(empty, 8.0, p.card_border, 1.0);
            self.renderer.draw_text(
                s.daemon_offline_diag,
                rect(x + 14.0, y, x + w - 118.0, y + 44.0),
                &self.renderer.font_small,
                p.text_secondary,
                false,
                false,
                true,
            );
            self.draw_button(
                rect(x + w - 108.0, y + 8.0, x + w - 10.0, y + 36.0),
                s.btn_start_engine,
                true,
                Action::StartDaemon,
            );
            y += 52.0;
        }

        // Language, Theme, Installation, Autostart & Maintenance card
        y += 4.0;
        y = self.draw_section_label(x, y, w, s.sec_install);
        let card = rect(x, y, x + w, y + 220.0);
        self.renderer.fill_glass(card, 9.0, p.card_bg, p.glass_rim);
        self.renderer
            .stroke_round_rect(card, 9.0, p.card_border, 1.0);

        // Row 1: 5-Language Selector (Auto | 中文 | 日本語 | EN | ES | FR)
        self.draw_inline_segmented(
            x,
            y + 2.0,
            w,
            s.lbl_language,
            s.sub_language,
            &[
                (s.opt_lang_auto, LanguageSetting::Auto),
                ("中文", LanguageSetting::Zh),
                ("日本語", LanguageSetting::Ja),
                ("EN", LanguageSetting::En),
                ("ES", LanguageSetting::Es),
                ("FR", LanguageSetting::Fr),
            ],
            self.config.language,
            Action::SetLanguage,
        );
        self.draw_divider(x, y + 44.0, w);

        // Row 2: Visual Theme Style (Warm Gemini Prism | Ocean Flow | Native Win11)
        self.draw_inline_segmented(
            x,
            y + 44.0,
            w,
            s.lbl_ui_theme,
            s.sub_ui_theme,
            &[
                (s.opt_theme_warm, UiThemeStyle::Warm),
                (s.opt_theme_ocean, UiThemeStyle::Ocean),
                (s.opt_theme_win11, UiThemeStyle::Win11),
            ],
            self.config.ui_theme,
            Action::SetUiTheme,
        );
        self.draw_divider(x, y + 86.0, w);

        // Row 3: Install Status
        let r2y = y + 88.0;
        let (status_dot, status_text, is_installed) = match &self.install_status {
            InstallStatus::InstalledAndRunningFromInstallDir => (
                p.status_active,
                format!(
                    "{}  ·  {}",
                    s.st_installed,
                    crate::install::installed_exe_path().display()
                ),
                true,
            ),
            InstallStatus::InstalledElsewhere(p_exe) => (
                p.status_eco,
                format!("{}  ·  {}", s.st_installed_elsewhere, p_exe.display()),
                false,
            ),
            InstallStatus::PortableInDownloads => (p.status_eco, s.st_portable_dl.to_string(), false),
            InstallStatus::Portable => (p.status_paused, s.st_portable.to_string(), false),
        };

        self.renderer
            .fill_circle(x + 15.0, r2y + 18.0, 4.0, status_dot);
        self.renderer.draw_text(
            &status_text,
            rect(x + 26.0, r2y + 4.0, x + w - 12.0, r2y + 32.0),
            &self.renderer.font_body_semi,
            p.text_primary,
            false,
            false,
            true,
        );
        self.draw_divider(x, r2y + 36.0, w);

        // Row 3: Autostart toggle + Open folder + GitHub Releases
        let r3y = r2y + 38.0;
        let auto_rc = rect(x + 12.0, r3y + 2.0, x + w - 232.0, r3y + 36.0);
        self.renderer.draw_text(
            s.tog_autostart,
            rect(x + 14.0, r3y + 2.0, x + w - 290.0, r3y + 36.0),
            &self.renderer.font_body,
            p.text_primary,
            false,
            false,
            true,
        );
        self.draw_toggle_pill(x + w - 282.0, r3y + 9.0, self.config.autostart);
        self.hits.push(HitRegion {
            rect: auto_rc,
            action: Action::ToggleAutostart,
        });

        self.draw_button(
            rect(x + w - 222.0, r3y + 6.0, x + w - 120.0, r3y + 32.0),
            s.btn_open_folder,
            false,
            Action::OpenInstallFolder,
        );
        self.draw_button(
            rect(x + w - 112.0, r3y + 6.0, x + w - 12.0, r3y + 32.0),
            s.btn_check_update,
            false,
            Action::OpenReleases,
        );
        self.draw_divider(x, r3y + 40.0, w);

        // Row 4: 4 compact maintenance action buttons
        let bg = 8.0;
        let bw = (w - 24.0 - bg * 3.0) / 4.0;
        let by1 = r3y + 48.0;
        let by2 = r3y + 80.0;

        self.draw_button(
            rect(x + 12.0, by1, x + 12.0 + bw, by2),
            if is_installed {
                s.btn_repair_shortcuts
            } else {
                s.btn_install_now
            },
            !is_installed,
            Action::InstallToMachine,
        );
        self.draw_button(
            rect(x + 12.0 + (bw + bg), by1, x + 12.0 + bw * 2.0 + bg, by2),
            s.btn_reattach,
            false,
            Action::ReattachDesktop,
        );
        self.draw_button(
            rect(
                x + 12.0 + (bw + bg) * 2.0,
                by1,
                x + 12.0 + bw * 3.0 + bg * 2.0,
                by2,
            ),
            s.btn_trim,
            false,
            Action::TrimVram,
        );

        let un_rc = rect(
            x + 12.0 + (bw + bg) * 3.0,
            by1,
            x + w - 12.0,
            by2,
        );
        let un_hov = pt_in_rect(self.mouse_x, self.mouse_y, un_rc);
        self.renderer.fill_round_rect(
            un_rc,
            6.0,
            if self.confirm_uninstall {
                rgba(220, 38, 38, 0.85)
            } else if un_hov {
                rgba(248, 113, 113, 0.20)
            } else {
                p.control_bg
            },
        );
        self.renderer.stroke_round_rect(
            un_rc,
            6.0,
            if self.confirm_uninstall {
                p.danger
            } else {
                p.control_border
            },
            1.0,
        );
        self.renderer.draw_text(
            if self.confirm_uninstall {
                s.btn_confirm_uninstall
            } else {
                s.btn_uninstall
            },
            un_rc,
            &self.renderer.font_small,
            if self.confirm_uninstall {
                rgba(255, 255, 255, 1.0)
            } else {
                p.danger
            },
            true,
            false,
            true,
        );
        self.hits.push(HitRegion {
            rect: un_rc,
            action: Action::UninstallApp,
        });

        y + 228.0
    }

    fn draw_divider(&self, x: f32, y: f32, w: f32) {
        self.renderer
            .draw_line(x + 12.0, y, x + w - 12.0, y, self.palette.divider, 1.0);
    }

    fn draw_section_label(&self, x: f32, y: f32, w: f32, title: &str) -> f32 {
        let p = self.palette;
        self.renderer.fill_round_rect_gradient(
            rect(x + 2.0, y + 4.0, x + 5.0, y + 16.0),
            1.5,
            p.accent_start,
            p.accent_mid,
            p.accent_end,
        );
        self.renderer.draw_text(
            title,
            rect(x + 11.0, y, x + w, y + 20.0),
            &self.renderer.font_heading,
            p.text_primary,
            false,
            false,
            true,
        );
        y + 23.0
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_inline_segmented<T: Copy + PartialEq>(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        title: &str,
        sub: &str,
        options: &[(&str, T)],
        current: T,
        make_action: fn(T) -> Action,
    ) {
        let p = self.palette;
        let seg_area_w = if options.len() >= 6 {
            (w * 0.62).clamp(290.0, 460.0)
        } else {
            (w * 0.56).clamp(260.0, 410.0)
        };
        let left_max = x + w - seg_area_w - 16.0;

        self.renderer.draw_text(
            title,
            rect(x + 14.0, y + 4.0, left_max, y + 22.0),
            &self.renderer.font_body_semi,
            p.text_primary,
            false,
            false,
            true,
        );
        self.renderer.draw_text(
            sub,
            rect(x + 14.0, y + 21.0, left_max, y + 37.0),
            &self.renderer.font_caption,
            p.text_secondary,
            false,
            false,
            true,
        );

        let gap = 4.0;
        let n = options.len().max(1);
        let bw = (seg_area_w - gap * (n - 1) as f32) / n as f32;
        let start_x = x + w - 12.0 - seg_area_w;

        for (i, (lbl, val)) in options.iter().enumerate() {
            let bx = start_x + i as f32 * (bw + gap);
            let brc = rect(bx, y + 7.0, bx + bw, y + 33.0);
            let active = *val == current;
            let hov = pt_in_rect(self.mouse_x, self.mouse_y, brc);

            if active {
                self.renderer.fill_round_rect_gradient(brc, 6.0, p.accent_start, p.accent_mid, p.accent_end);
                self.renderer.draw_text(
                    lbl,
                    brc,
                    &self.renderer.font_caption,
                    p.accent_text,
                    true,
                    false,
                    true,
                );
            } else {
                self.renderer.fill_round_rect(
                    brc,
                    6.0,
                    if hov { p.card_hover } else { p.control_bg },
                );
                self.renderer
                    .stroke_round_rect(brc, 6.0, p.control_border, 0.9);
                self.renderer.draw_text(
                    lbl,
                    brc,
                    &self.renderer.font_small,
                    p.text_primary,
                    true,
                    false,
                    true,
                );
            }
            self.hits.push(HitRegion {
                rect: brc,
                action: make_action(*val),
            });
        }
    }

    fn draw_paired_toggles(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        left: (&str, bool, Action),
        right: (&str, bool, Action),
    ) {
        let p = self.palette;
        let mid = x + w * 0.5;
        self.renderer
            .draw_line(mid, y + 7.0, mid, y + 33.0, p.divider, 1.0);

        let lrc = rect(x + 4.0, y + 2.0, mid - 4.0, y + 38.0);
        if pt_in_rect(self.mouse_x, self.mouse_y, lrc) {
            self.renderer.fill_round_rect(lrc, 6.0, p.nav_hover);
        }
        self.renderer.draw_text(
            left.0,
            rect(x + 14.0, y + 2.0, mid - 58.0, y + 38.0),
            &self.renderer.font_small,
            p.text_primary,
            false,
            false,
            true,
        );
        self.draw_toggle_pill(mid - 52.0, y + 10.0, left.1);
        self.hits.push(HitRegion {
            rect: lrc,
            action: left.2,
        });

        let rrc = rect(mid + 4.0, y + 2.0, x + w - 4.0, y + 38.0);
        if pt_in_rect(self.mouse_x, self.mouse_y, rrc) {
            self.renderer.fill_round_rect(rrc, 6.0, p.nav_hover);
        }
        self.renderer.draw_text(
            right.0,
            rect(mid + 14.0, y + 2.0, x + w - 58.0, y + 38.0),
            &self.renderer.font_small,
            p.text_primary,
            false,
            false,
            true,
        );
        self.draw_toggle_pill(x + w - 52.0, y + 10.0, right.1);
        self.hits.push(HitRegion {
            rect: rrc,
            action: right.2,
        });
    }

    fn draw_toggle_pill(&self, x: f32, y: f32, on: bool) {
        let p = self.palette;
        let sw = rect(x, y, x + 38.0, y + 20.0);
        if on {
            self.renderer.fill_round_rect_gradient(sw, 10.0, p.accent_start, p.accent_mid, p.accent_end);
            self.renderer
                .fill_circle(sw.right - 10.0, y + 10.0, 6.2, p.accent_text);
        } else {
            self.renderer.fill_round_rect(sw, 10.0, p.control_bg);
            self.renderer
                .stroke_round_rect(sw, 10.0, p.control_border, 1.1);
            self.renderer
                .fill_circle(sw.left + 10.0, y + 10.0, 5.8, p.text_secondary);
        }
    }

    fn draw_button(&mut self, brc: D2D_RECT_F, label: &str, primary: bool, action: Action) {
        let p = self.palette;
        let hov = pt_in_rect(self.mouse_x, self.mouse_y, brc);
        if primary {
            if hov {
                self.renderer
                    .fill_round_rect_gradient(brc, 6.0, p.accent_hover_start, p.accent_hover_mid, p.accent_hover_end);
            } else {
                self.renderer
                    .fill_round_rect_gradient(brc, 6.0, p.accent_start, p.accent_mid, p.accent_end);
            }
            self.renderer.draw_text(
                label,
                brc,
                &self.renderer.font_caption,
                p.accent_text,
                true,
                false,
                true,
            );
        } else {
            self.renderer.fill_round_rect(
                brc,
                6.0,
                if hov { p.card_hover } else { p.control_bg },
            );
            self.renderer
                .stroke_round_rect(brc, 6.0, p.control_border, 0.9);
            self.renderer.draw_text(
                label,
                brc,
                &self.renderer.font_small,
                p.text_primary,
                true,
                false,
                true,
            );
        }
        self.hits.push(HitRegion { rect: brc, action });
    }

    fn draw_status_bar(&self, w: f32, h: f32) {
        let p = self.palette;
        let s = tr(self.lang);
        let top = h - STATUS_BAR_H;
        self.renderer
            .fill_round_rect(rect(0.0, top, w, h), 0.0, p.status_bg);
        self.renderer.draw_gradient_line(
            0.0,
            top,
            w,
            top,
            D2D1_COLOR_F {
                a: if p.dark { 0.38 } else { 0.28 },
                ..p.accent_start
            },
            p.divider,
            1.0,
        );

        let (dot_color, left_text) = if let Some(ref t) = self.telemetry {
            let (st, path, fps) = t
                .monitors
                .first()
                .map(|m| (m.state.as_str(), m.render_path.as_str(), m.fps))
                .unwrap_or(("Idle", "Idle", 0.0));
            (
                state_color(&p, st),
                format!(
                    "{} · {} · {} · {:.0}fps · {:.1} MB",
                    st,
                    short_gpu_name(&t.adapter_name),
                    path,
                    fps,
                    t.working_set_mb
                ),
            )
        } else {
            (p.text_secondary, s.status_offline_bar.to_string())
        };

        // Luminous status orb (soft outer halo + crisp core)
        self.renderer.fill_circle(
            17.0,
            top + STATUS_BAR_H * 0.5,
            6.4,
            D2D1_COLOR_F {
                a: 0.24,
                ..dot_color
            },
        );
        self.renderer
            .fill_circle(17.0, top + STATUS_BAR_H * 0.5, 3.6, dot_color);
        self.renderer.draw_text(
            &left_text,
            rect(28.0, top, w - 230.0, h),
            &self.renderer.font_caption,
            p.text_secondary,
            false,
            false,
            true,
        );

        if let Some(ref toast) = self.toast {
            self.renderer.draw_text(
                toast,
                rect(w - 236.0, top, w - 14.0, h),
                &self.renderer.font_caption,
                p.mint_text,
                false,
                true,
                true,
            );
        }
    }
}

fn toggle_app_rule(list: &mut Vec<String>, proc_name: &str) {
    let lower = proc_name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return;
    }
    if list.iter().any(|x| x.eq_ignore_ascii_case(&lower)) {
        list.retain(|x| !x.eq_ignore_ascii_case(&lower));
    } else {
        list.push(lower);
    }
}

fn chip_width_dip(label: &str) -> f32 {
    (label.chars().count() as f32 * 6.8 + 18.0).clamp(58.0, 148.0)
}

fn measure_chip_flow_height(max_w: f32, chips: &[(String, bool, Action)]) -> f32 {
    if chips.is_empty() {
        return 24.0;
    }
    let mut cx = 0.0f32;
    let mut rows = 1usize;
    for (label, _, _) in chips {
        let cw = chip_width_dip(label);
        if cx > 0.0 && cx + cw > max_w {
            cx = 0.0;
            rows += 1;
        }
        cx += cw + 6.0;
    }
    rows as f32 * 28.0 - 4.0
}

fn short_gpu_name(name: &str) -> String {
    name.replace("(R)", "")
        .replace("(TM)", "")
        .replace("  ", " ")
        .trim()
        .to_string()
}

fn state_color(p: &ThemePalette, state: &str) -> D2D1_COLOR_F {
    match state {
        "Active" => p.status_active,
        "EcoThrottled" => p.status_eco,
        "Paused" => p.status_paused,
        "Hibernated" => p.status_hibernated,
        _ => p.text_secondary,
    }
}

fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

fn pt_in_rect(x: f32, y: f32, r: D2D_RECT_F) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

unsafe fn run_deferred_ui_task(task: DeferredUiTask) {
    let already_open = SETTINGS_MODAL_OPEN.with(|flag| {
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
    struct ModalResetGuard;
    impl Drop for ModalResetGuard {
        fn drop(&mut self) {
            SETTINGS_MODAL_OPEN.with(|flag| flag.set(false));
        }
    }
    let _guard = ModalResetGuard;

    match task {
        DeferredUiTask::PickVideo { hwnd, lang } => {
            let paths = pick_video_files(hwnd, lang);
            if !paths.is_empty() {
                SETTINGS_APP.with(|cell| {
                    if let Ok(mut borrow) = cell.try_borrow_mut() {
                        if let Some(app) = borrow.as_mut() {
                            app.import_paths(paths);
                        }
                    }
                });
            }
        }
        DeferredUiTask::PickBlacklistExe { hwnd, lang } => {
            if let Some(exe) = pick_executable_name(hwnd, lang) {
                SETTINGS_APP.with(|cell| {
                    if let Ok(mut borrow) = cell.try_borrow_mut() {
                        if let Some(app) = borrow.as_mut() {
                            if !app
                                .config
                                .force_hibernate_apps
                                .iter()
                                .any(|x| x.eq_ignore_ascii_case(&exe))
                            {
                                app.config.force_hibernate_apps.push(exe);
                                let msg = tr(app.lang).toast_saved;
                                app.save_and_reload(msg);
                            }
                        }
                    }
                });
            }
        }
        DeferredUiTask::PickWhitelistExe { hwnd, lang } => {
            if let Some(exe) = pick_executable_name(hwnd, lang) {
                SETTINGS_APP.with(|cell| {
                    if let Ok(mut borrow) = cell.try_borrow_mut() {
                        if let Some(app) = borrow.as_mut() {
                            if !app
                                .config
                                .ignore_occlusion_apps
                                .iter()
                                .any(|x| x.eq_ignore_ascii_case(&exe))
                            {
                                app.config.ignore_occlusion_apps.push(exe);
                                let msg = tr(app.lang).toast_saved;
                                app.save_and_reload(msg);
                            }
                        }
                    }
                });
            }
        }
        DeferredUiTask::Uninstall => {
            let _ = uninstall_self(false, true);
            PostQuitMessage(0);
        }
    }
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_GETMINMAXINFO && lparam.0 != 0 {
        let dpi = GetDpiForWindow(hwnd).max(96) as i32;
        let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
        let mut min_w = (MIN_W_DIP * dpi) / 96;
        let mut min_h = (MIN_H_DIP * dpi) / 96;
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            min_w = min_w.min((mi.rcWork.right - mi.rcWork.left - 24).max(480));
            min_h = min_h.min((mi.rcWork.bottom - mi.rcWork.top - 24).max(360));
        }
        mmi.ptMinTrackSize.x = min_w;
        mmi.ptMinTrackSize.y = min_h;
        return LRESULT(0);
    }

    // Run synchronous window-positioning APIs BEFORE borrowing `SETTINGS_APP` so nested
    // `WM_WINDOWPOSCHANGED` / `WM_SIZE` messages sent by Win32 never hit an active `RefCell` borrow.
    if msg == WM_DPICHANGED && lparam.0 != 0 {
        let suggested = &*(lparam.0 as *const RECT);
        let _ = SetWindowPos(
            hwnd,
            None,
            suggested.left,
            suggested.top,
            suggested.right - suggested.left,
            suggested.bottom - suggested.top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    } else if msg == WM_DISPLAYCHANGE {
        clamp_window_to_monitor(hwnd);
    }

    let (handled, deferred) = SETTINGS_APP.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            return (false, None);
        };
        let Some(app) = borrow.as_mut() else {
            return (false, None);
        };

        let mut deferred_task = None;
        let handled = match msg {
            WM_ERASEBKGND => true,
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let _ = BeginPaint(hwnd, &mut ps);
                app.render();
                let _ = EndPaint(hwnd, &ps);
                true
            }
            WM_SIZE => {
                let w = (lparam.0 & 0xFFFF) as u32;
                let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
                if w > 0 && h > 0 {
                    let dpi = GetDpiForWindow(hwnd).max(96) as f32;
                    let _ = app.renderer.resize(w, h, dpi);
                    app.render();
                }
                true
            }
            WM_DPICHANGED => {
                let dpi = (wparam.0 & 0xFFFF).max(96) as f32;
                let mut cr = RECT::default();
                let _ = GetClientRect(hwnd, &mut cr);
                let _ = app.renderer.resize(
                    (cr.right - cr.left).max(64) as u32,
                    (cr.bottom - cr.top).max(64) as u32,
                    dpi,
                );
                app.render();
                true
            }
            WM_DISPLAYCHANGE => {
                let mut cr = RECT::default();
                let _ = GetClientRect(hwnd, &mut cr);
                let dpi = GetDpiForWindow(hwnd).max(96) as f32;
                let _ = app.renderer.resize(
                    (cr.right - cr.left).max(64) as u32,
                    (cr.bottom - cr.top).max(64) as u32,
                    dpi,
                );
                app.render();
                true
            }
            WM_SETTINGCHANGE => {
                app.palette = ThemePalette::from_system_with_style(app.config.ui_theme);
                apply_win11_mica(hwnd, app.palette.dark);
                app.request_repaint();
                true
            }
            WM_MOUSEMOVE => {
                let px = (lparam.0 & 0xFFFF) as i16 as f32;
                let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                let scale = 96.0 / app.renderer.dpi;
                app.mouse_x = px * scale;
                app.mouse_y = py * scale;
                let hovering_hit = app
                    .hits
                    .iter()
                    .any(|h| pt_in_rect(app.mouse_x, app.mouse_y, h.rect));
                let cursor_id = if hovering_hit { IDC_HAND } else { IDC_ARROW };
                if let Ok(cur) = LoadCursorW(None, cursor_id) {
                    SetCursor(cur);
                }
                app.request_repaint();
                true
            }
            WM_LBUTTONDOWN => {
                let px = (lparam.0 & 0xFFFF) as i16 as f32;
                let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                let scale = 96.0 / app.renderer.dpi;
                app.mouse_x = px * scale;
                app.mouse_y = py * scale;
                deferred_task = app.handle_click();
                true
            }
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                if vk == VK_ESCAPE.0 {
                    let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                    true
                } else if ctrl {
                    let next_tab = match vk {
                        0x31 => Some(Tab::Wallpapers),
                        0x32 => Some(Tab::EcoPlayback),
                        0x33 => Some(Tab::SystemDiag),
                        _ => None,
                    };
                    if let Some(t) = next_tab {
                        if app.tab != t {
                            app.tab = t;
                            app.scroll_y = 0.0;
                            if t == Tab::EcoPlayback {
                                app.running_apps = enumerate_running_window_apps();
                            }
                            app.request_repaint();
                        }
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) as u16) as i16 as f32;
                app.scroll_y = (app.scroll_y - delta * 0.42).clamp(0.0, app.max_scroll);
                app.request_repaint();
                true
            }
            WM_DROPFILES => {
                let hdrop = HDROP(wparam.0 as *mut _);
                let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None);
                let mut paths = Vec::new();
                for i in 0..count {
                    let len = DragQueryFileW(hdrop, i, None);
                    if len > 0 {
                        let mut buf = vec![0u16; (len + 1) as usize];
                        let copied = DragQueryFileW(hdrop, i, Some(&mut buf));
                        if copied > 0 {
                            paths.push(String::from_utf16_lossy(&buf[..copied as usize]));
                        }
                    }
                }
                DragFinish(hdrop);
                app.import_paths(paths);
                true
            }
            WM_THUMBNAIL_READY => {
                app.request_repaint();
                true
            }
            WM_OPTIMIZE_DONE => {
                app.handle_optimize_done();
                true
            }
            WM_TIMER => {
                if wparam.0 == TIMER_TELEMETRY_POLL {
                    app.telemetry = ipc::query_telemetry();
                    app.request_repaint();
                }
                true
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                true
            }
            _ => false,
        };
        (handled, deferred_task)
    });

    if let Some(task) = deferred {
        run_deferred_ui_task(task);
    }

    if handled {
        LRESULT(if msg == WM_ERASEBKGND { 1 } else { 0 })
    } else {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_wnd_proc_reentrant_borrow_does_not_panic() {
        // Simulate a nested Win32 callback (such as WM_ENABLE / WM_TIMER while a modal
        // file dialog or SetWindowPos runs) arriving while SETTINGS_APP is already mutably borrowed.
        SETTINGS_APP.with(|cell| {
            let _held = cell.borrow_mut();
            unsafe {
                let _ = settings_wnd_proc(
                    HWND::default(),
                    WM_TIMER,
                    WPARAM(TIMER_TELEMETRY_POLL),
                    LPARAM(0),
                );
                // WM_ENABLE = 0x000A (sent synchronously by IFileOpenDialog::Show to its owner)
                let _ = settings_wnd_proc(HWND::default(), 0x000A, WPARAM(0), LPARAM(0));
            }
        });
    }
}
