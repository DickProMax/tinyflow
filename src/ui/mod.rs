pub mod flow_progress;
pub mod metrics;
pub mod renderer;
pub mod theme;
pub mod thumbnails;
pub mod tray_menu;
pub mod widgets;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;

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
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
    VK_BACK, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_UP,
};
use windows::Win32::UI::Shell::{
    DragAcceptFiles, DragFinish, DragQueryFileW, SHFileOperationW, FOF_ALLOWUNDO,
    FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FO_DELETE, HDROP, SHFILEOPSTRUCTW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW, FindWindowW,
    GetClientRect, GetMessageW, IsIconic, IsWindowVisible, KillTimer, LoadCursorW, PostMessageW,
    PostQuitMessage, RegisterClassExW, SendMessageW, SetCursor, SetForegroundWindow, SetTimer,
    SetWindowPos, ShowWindow, TranslateMessage, HICON, HTCLIENT, ICON_BIG, ICON_SMALL, IDC_ARROW,
    IDC_HAND, IDC_IBEAM, MINMAXINFO, MSG, SWP_NOACTIVATE, SWP_NOZORDER, SW_RESTORE, SW_SHOW,
    WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_DESTROY,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_DROPFILES, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONUP,
    WM_SETCURSOR, WM_SETICON, WM_SETTINGCHANGE, WM_SIZE, WM_TIMER, WNDCLASSEXW,
    WS_EX_ACCEPTFILES, WS_EX_NOREDIRECTIONBITMAP, WS_OVERLAPPEDWINDOW,
};

use crate::config::{
    is_mp4_file, is_supported_video_file, set_autostart_enabled, AppConfig, BatteryPolicy,
    ImportResolution, OcclusionMode, PlaylistOrder, PlaylistScheduler, ScaleMode, UiLayout,
    UiThemeStyle, PLAYLIST_ON_BOOT, PLAYLIST_ON_VIDEO_END,
};
use crate::i18n::{tr, Lang, LanguageSetting};
use crate::icon::{create_window_icons, render_app_icon_bgra};
use crate::install::{
    copy_text_to_clipboard, detect_install_status, install_self, open_github_star_page,
    open_install_folder, open_releases_page, InstallStatus, APP_VERSION, GITHUB_REPO_URL,
};
use crate::ipc::{self, DaemonTelemetry};
use crate::monitor::occlusion::enumerate_running_window_apps;
use crate::tray::{pick_executable_name, pick_video_files};
use metrics::{
    CONTENT_MAX_W, DEFAULT_H_DIP, DEFAULT_W_DIP, H_CTRL, H_STATUS, MIN_H_DIP, MIN_W_DIP,
    NAV_COLLAPSE_BELOW, NAV_ITEM_H, NAV_W, NAV_W_COMPACT, PAGE_PAD_TOP, PAGE_PAD_X, R_CTRL,
    R_INNER, SP_1, SP_2, SP_3, SP_4,
};
use renderer::D2DRenderer;
use theme::{apply_win11_mica, rgba, ThemePalette};
use thumbnails::{ThumbnailLoader, WM_THUMBNAIL_READY};
use widgets::ButtonKind;

const SETTINGS_CLASS: PCWSTR = w!("TinyFlowSettingsWindow");
const BRAND_ICON_KEY: &str = "__tinyflow_brand_icon__";
const TIMER_TELEMETRY_POLL: usize = 101;
const TIMER_WAVE_ANIM: usize = 102;
const WM_OPTIMIZE_DONE: u32 = WM_APP + 41;
const WM_TELEMETRY_READY: u32 = WM_APP + 43;
const WM_INSTALL_DONE: u32 = WM_APP + 44;
const WM_DELETE_DONE: u32 = WM_APP + 45;
const WM_MOUSELEAVE_MSG: u32 = 0x02A3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tab {
    Wallpapers,
    Playback,
    Power,
    System,
}

#[derive(Debug, Clone)]
pub(super) enum Action {
    SelectTab(Tab),
    SetLanguage(LanguageSetting),
    SetUiTheme(UiThemeStyle),
    SetUiLayout(UiLayout),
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
    ConfirmCompressPrompt,
    DismissCompressPrompt,
    SetScaleMode(ScaleMode),
    SetCoverOffsetX(u8),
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
    OpenGithubStar,
    ShareProject,
    StarPromptAccept,
    StarPromptLater,
    StarPromptDismiss,
    ReattachDesktop,
    TrimVram,
    QuitDaemon,
    ToggleInfo(String, f32, f32),
    OpenCardMenu(String, f32, f32),
    CardMenuExec(CardMenuCmd),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CardMenuCmd {
    Compress(ImportResolution),
    Apply,
    Reveal,
    RemoveFromLibrary,
    DeleteFile,
}

#[derive(Clone)]
struct CardMenuItem {
    label: String,
    cmd: Option<CardMenuCmd>,
    disabled: bool,
    danger: bool,
}

#[derive(Clone)]
struct CardContextMenu {
    path: String,
    anchor_x: f32,
    anchor_y: f32,
    rect: D2D_RECT_F,
    items: Vec<CardMenuItem>,
    confirm_delete: bool,
}

pub(super) struct HitRegion {
    pub rect: D2D_RECT_F,
    pub action: Action,
}

#[derive(Clone)]
struct OversizePrompt {
    path: String,
    info: crate::player::transcode::OversizeInfo,
}

struct TranscodeJobResult {
    converted: Vec<PathBuf>,
    errors: Vec<String>,
    apply_first: bool,
    was_import: bool,
}

#[derive(Clone, Copy)]
struct ScrollbarGeom {
    track_rect: D2D_RECT_F,
    thumb_top: f32,
    thumb_h: f32,
}

#[derive(Clone, Copy)]
struct CoverPreviewGeom {
    vid_rect: D2D_RECT_F,
    crop_rect: D2D_RECT_F,
    has_horiz_crop: bool,
}

#[derive(Clone)]
struct LibraryItemGeom {
    index: usize,
    path: String,
    rect: D2D_RECT_F,
}

#[derive(Clone)]
struct LibraryDragState {
    source_idx: usize,
    path: String,
    start_x: f32,
    start_y: f32,
    grab_dx: f32,
    grab_dy: f32,
    item_w: f32,
    item_h: f32,
    active: bool,
    target_idx: usize,
}

pub(super) struct SettingsApp {
    hwnd: HWND,
    pub(super) renderer: D2DRenderer,
    pub(super) palette: ThemePalette,
    config: AppConfig,
    pub(super) lang: Lang,
    telemetry: Option<DaemonTelemetry>,
    install_status: InstallStatus,
    thumbs: ThumbnailLoader,
    tab: Tab,
    pub(super) mouse_x: f32,
    pub(super) mouse_y: f32,
    scroll_y: f32,
    max_scroll: f32,
    pub(super) hits: Vec<HitRegion>,
    icon_big: Option<HICON>,
    icon_small: Option<HICON>,
    toast: Option<String>,
    optimizing: bool,
    optimize_rx: Option<Receiver<TranscodeJobResult>>,
    optimize_progress: Option<Arc<crate::player::transcode::TranscodeProgress>>,
    optimize_label: String,
    wave_phase: f32,
    telemetry_rx: Option<Receiver<Option<DaemonTelemetry>>>,
    telemetry_in_flight: bool,
    installing: bool,
    install_rx: Option<Receiver<Result<PathBuf, String>>>,
    oversize_prompt: Option<OversizePrompt>,
    copy_meta: HashMap<String, String>,
    missing_paths: HashSet<String>,
    running_apps: Vec<String>,
    editing_group: bool,
    active_info: Option<(String, f32, f32)>,
    card_menu: Option<CardContextMenu>,
    delete_rx: Option<Receiver<Result<String, String>>>,
    tracking_mouse_leave: bool,
    last_hover_idx: Option<usize>,
    body_bounds: (f32, f32),
    scrollbar: Option<ScrollbarGeom>,
    dragging_scrollbar: bool,
    drag_grab_offset: f32,
    scrollbar_hovered: bool,
    star_prompt_open: bool,
    star_prompt_checked_live: bool,
    star_modal_rect: Option<D2D_RECT_F>,
    library_items: Vec<LibraryItemGeom>,
    drag_wallpaper: Option<LibraryDragState>,
    cover_preview: Option<CoverPreviewGeom>,
    cover_input_rect: Option<D2D_RECT_F>,
    cover_input_focused: bool,
    cover_input_buf: String,
    cover_input_replace_on_type: bool,
    dragging_cover_pos: bool,
    cover_drag_grab_x: f32,
    cover_last_push: Option<std::time::Instant>,
    active_video_dims: Option<(String, u32, u32)>,
}

/// Modal dialogs and OS-blocking tasks MUST execute outside `SETTINGS_APP`'s `RefCell` borrow,
/// because Win32 modal loops (`IFileOpenDialog::Show`, `MessageBoxW`) synchronously send
/// `WM_ENABLE`, `WM_ACTIVATE`, `WM_PAINT`, `WM_TIMER`, etc. back into `settings_wnd_proc`.
enum DeferredUiTask {
    PickVideo { hwnd: HWND, lang: Lang },
    PickBlacklistExe { hwnd: HWND, lang: Lang },
    PickWhitelistExe { hwnd: HWND, lang: Lang },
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

        let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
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
            if com_ok {
                CoUninitialize();
            }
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

        let mut config = AppConfig::load();
        if config.seed_builtin_default_wallpaper() {
            let _ = config.save();
        }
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
            let _ = DestroyWindow(hwnd);
            if com_ok {
                CoUninitialize();
            }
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
        let running_apps = Vec::new();
        let telemetry = None;
        let install_status = detect_install_status();
        let star_prompt_open = config.should_show_star_prompt(0);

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
            mouse_x: -1.0,
            mouse_y: -1.0,
            scroll_y: 0.0,
            max_scroll: 0.0,
            hits: Vec::new(),
            icon_big,
            icon_small,
            toast: None,
            optimizing: false,
            optimize_rx: None,
            optimize_progress: None,
            optimize_label: String::new(),
            wave_phase: 0.0,
            telemetry_rx: None,
            telemetry_in_flight: false,
            installing: false,
            install_rx: None,
            oversize_prompt: None,
            copy_meta: HashMap::new(),
            missing_paths,
            running_apps,
            editing_group: false,
            active_info: None,
            card_menu: None,
            delete_rx: None,
            tracking_mouse_leave: false,
            last_hover_idx: None,
            body_bounds: (0.0, DEFAULT_H_DIP as f32 - H_STATUS),
            scrollbar: None,
            dragging_scrollbar: false,
            drag_grab_offset: 0.0,
            scrollbar_hovered: false,
            star_prompt_open,
            star_prompt_checked_live: star_prompt_open,
            star_modal_rect: None,
            library_items: Vec::new(),
            drag_wallpaper: None,
            cover_preview: None,
            cover_input_rect: None,
            cover_input_focused: false,
            cover_input_buf: String::new(),
            cover_input_replace_on_type: false,
            dragging_cover_pos: false,
            cover_drag_grab_x: 0.0,
            cover_last_push: None,
            active_video_dims: None,
        };
        app.render();
        // Non-blocking startup sync: show window instantly and ensure daemon/telemetry asynchronously.
        if auto_start_daemon {
            app.send_ipc_async_and_refresh("STATUS", true);
        } else {
            app.request_async_telemetry();
        }

        SETTINGS_APP.with(|cell| {
            *cell.borrow_mut() = Some(app);
        });

        let _ = ShowWindow(hwnd, SW_SHOW);
        // Matches daemon's 2s telemetry cadence; skipped automatically when minimized or unchanged.
        let _ = SetTimer(hwnd, TIMER_TELEMETRY_POLL, 2000, None);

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
        if com_ok {
            CoUninitialize();
        }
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

    fn request_async_telemetry(&mut self) {
        if self.telemetry_in_flight {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.telemetry_rx = Some(rx);
        self.telemetry_in_flight = true;
        let hwnd_raw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let fresh = ipc::query_telemetry();
            let _ = tx.send(fresh);
            unsafe {
                let _ = PostMessageW(
                    HWND(hwnd_raw as *mut _),
                    WM_TELEMETRY_READY,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }

    fn send_ipc_async_and_refresh(&mut self, cmd: &'static str, auto_start_if_offline: bool) {
        let (tx, rx) = mpsc::channel();
        self.telemetry_rx = Some(rx);
        self.telemetry_in_flight = true;
        let hwnd_raw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let sent = ipc::send_command(cmd).is_some();
            if !sent && auto_start_if_offline {
                if let Ok(exe) = std::env::current_exe() {
                    if std::process::Command::new(exe).arg("--silent").spawn().is_ok() {
                        for _ in 0..8 {
                            std::thread::sleep(std::time::Duration::from_millis(80));
                            if let Some(tele) = ipc::query_telemetry() {
                                let _ = tx.send(Some(tele));
                                unsafe {
                                    let _ = PostMessageW(
                                        HWND(hwnd_raw as *mut _),
                                        WM_TELEMETRY_READY,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
                                }
                                return;
                            }
                        }
                    }
                }
            }
            let fresh = ipc::query_telemetry();
            let _ = tx.send(fresh);
            unsafe {
                let _ = PostMessageW(
                    HWND(hwnd_raw as *mut _),
                    WM_TELEMETRY_READY,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }

    fn handle_telemetry_ready(&mut self) {
        self.telemetry_in_flight = false;
        let Some(rx) = self.telemetry_rx.take() else {
            return;
        };
        if let Ok(fresh) = rx.try_recv() {
            let mut need_repaint = false;
            if let Some(ref tele) = fresh {
                if tele.usage_seconds > self.config.usage_seconds {
                    self.config.usage_seconds = tele.usage_seconds;
                }
                if !self.star_prompt_checked_live {
                    self.star_prompt_checked_live = true;
                    if !self.star_prompt_open && self.config.should_show_star_prompt(tele.usage_seconds)
                    {
                        self.star_prompt_open = true;
                        need_repaint = true;
                    }
                }
            }
            if fresh != self.telemetry {
                self.telemetry = fresh;
                need_repaint = true;
            }
            if need_repaint {
                self.request_repaint();
            }
        }
    }

    fn handle_install_done(&mut self) {
        self.installing = false;
        let Some(rx) = self.install_rx.take() else {
            return;
        };
        if let Ok(result) = rx.try_recv() {
            match result {
                Ok(_) => {
                    self.install_status = detect_install_status();
                    self.config.dismiss_install_banner = true;
                    let _ = self.config.save();
                    self.toast = Some(tr(self.lang).toast_installed.to_string());
                    self.request_async_telemetry();
                }
                Err(e) => {
                    self.toast = Some(e);
                }
            }
            self.request_repaint();
        }
    }

    fn handle_delete_done(&mut self) {
        let Some(rx) = self.delete_rx.take() else {
            return;
        };
        if let Ok(result) = rx.try_recv() {
            let s = tr(self.lang);
            match result {
                Ok(_) => {
                    self.toast = Some(s.toast_file_deleted.to_string());
                    self.request_async_telemetry();
                }
                Err(_) => {
                    self.toast = Some(s.toast_file_delete_failed.to_string());
                }
            }
            self.request_repaint();
        }
    }

    fn open_card_context_menu(&mut self, path: String, anchor_x: f32, anchor_y: f32) {
        let s = tr(self.lang);
        let mut items = Vec::new();

        let is_copy = crate::player::transcode::is_compressed_copy_path(Path::new(&path));
        if !is_copy {
            let mut added_opt = false;
            // Same-bitrate Micro-DPB Low-VRAM remaster option (`0 B-frames` + `1 ref frame`):
            // slashes 4K decode VRAM by 65-75% without reducing resolution or visual bitrate!
            let stem_lower = Path::new(&path)
                .file_stem()
                .and_then(|st| st.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let already_orig = stem_lower.ends_with("_orig");
            if !already_orig {
                let exists_orig = crate::player::transcode::existing_copy_for_preset(
                    Path::new(&path),
                    ImportResolution::Original,
                )
                .is_some();
                items.push(CardMenuItem {
                    label: if exists_orig {
                        format!("{}{}", s.ctx_remaster_orig, s.ctx_copy_exists_suffix)
                    } else {
                        s.ctx_remaster_orig.to_string()
                    },
                    cmd: if exists_orig {
                        None
                    } else {
                        Some(CardMenuCmd::Compress(ImportResolution::Original))
                    },
                    disabled: exists_orig,
                    danger: false,
                });
                added_opt = true;
            }

            let (w, h) = crate::player::transcode::probe_video_dimensions(&path).unwrap_or((0, 0));
            let lower_presets = crate::player::transcode::lower_compression_presets(w, h);
            for preset in lower_presets {
                let label = match preset {
                    ImportResolution::P1440 => s.ctx_compress_2k,
                    ImportResolution::P1080 => s.ctx_compress_1080,
                    ImportResolution::P720 => s.ctx_compress_720,
                    ImportResolution::Original => continue,
                };
                let exists = crate::player::transcode::existing_copy_for_preset(
                    Path::new(&path),
                    preset,
                )
                .is_some();
                items.push(CardMenuItem {
                    label: if exists {
                        format!("{}{}", label, s.ctx_copy_exists_suffix)
                    } else {
                        label.to_string()
                    },
                    cmd: if exists {
                        None
                    } else {
                        Some(CardMenuCmd::Compress(preset))
                    },
                    disabled: exists,
                    danger: false,
                });
                added_opt = true;
            }
            if added_opt {
                items.push(CardMenuItem {
                    label: String::new(),
                    cmd: None,
                    disabled: true,
                    danger: false,
                });
            }
        }

        items.push(CardMenuItem {
            label: s.ctx_apply_wall.to_string(),
            cmd: Some(CardMenuCmd::Apply),
            disabled: false,
            danger: false,
        });
        items.push(CardMenuItem {
            label: s.ctx_reveal_file.to_string(),
            cmd: Some(CardMenuCmd::Reveal),
            disabled: false,
            danger: false,
        });
        items.push(CardMenuItem {
            label: String::new(),
            cmd: None,
            disabled: true,
            danger: false,
        });
        items.push(CardMenuItem {
            label: s.ctx_remove_wall.to_string(),
            cmd: Some(CardMenuCmd::RemoveFromLibrary),
            disabled: false,
            danger: false,
        });
        items.push(CardMenuItem {
            label: s.ctx_delete_file.to_string(),
            cmd: Some(CardMenuCmd::DeleteFile),
            disabled: false,
            danger: true,
        });

        self.active_info = None;
        self.card_menu = Some(CardContextMenu {
            path,
            anchor_x,
            anchor_y,
            rect: rect(0.0, 0.0, 0.0, 0.0),
            items,
            confirm_delete: false,
        });
        self.request_repaint();
    }

    fn handle_card_menu_cmd(&mut self, cmd: CardMenuCmd) {
        if cmd == CardMenuCmd::DeleteFile {
            let confirmed = self
                .card_menu
                .as_ref()
                .is_some_and(|m| m.confirm_delete);
            if !confirmed {
                if let Some(m) = self.card_menu.as_mut() {
                    m.confirm_delete = true;
                }
                self.request_repaint();
                return;
            }
        }

        let Some(menu) = self.card_menu.take() else {
            return;
        };
        let path = menu.path;
        let s = tr(self.lang);

        match cmd {
            CardMenuCmd::Compress(preset) => {
                self.start_mp4_convert_batch(vec![path], preset, true, false);
            }
            CardMenuCmd::Apply => {
                self.apply_video_to_target(path);
            }
            CardMenuCmd::Reveal => {
                let _ = std::process::Command::new("explorer.exe")
                    .arg(format!("/select,{}", path))
                    .spawn();
                self.request_repaint();
            }
            CardMenuCmd::RemoveFromLibrary => {
                self.config.remove_from_library(&path);
                self.copy_meta.remove(&path.to_ascii_lowercase());
                self.missing_paths.retain(|m| !m.eq_ignore_ascii_case(&path));
                self.renderer
                    .prune_thumbnails(&self.config.library, BRAND_ICON_KEY);
                self.thumbs.prune(&self.config.library);
                self.save_and_reload(s.toast_saved);
            }
            CardMenuCmd::DeleteFile => {
                self.delete_wallpaper_file_async(path);
            }
        }
    }

    fn delete_wallpaper_file_async(&mut self, path: String) {
        // Detach from library, groups, and active playback immediately so the daemon releases
        // its Media Foundation file lock before we move the file to the Windows Recycle Bin.
        self.config.remove_from_library(&path);
        self.copy_meta.remove(&path.to_ascii_lowercase());
        self.missing_paths.retain(|m| !m.eq_ignore_ascii_case(&path));
        if self
            .oversize_prompt
            .as_ref()
            .is_some_and(|pr| pr.path.eq_ignore_ascii_case(&path))
        {
            self.oversize_prompt = None;
        }
        let fallback = self.config.library.first().cloned().unwrap_or_default();
        if self.config.video_path.eq_ignore_ascii_case(&path) {
            self.config.video_path = fallback;
        }
        let _ = self.config.save();
        self.renderer
            .prune_thumbnails(&self.config.library, BRAND_ICON_KEY);
        self.thumbs.prune(&self.config.library);
        self.request_repaint();

        let (tx, rx) = mpsc::channel();
        self.delete_rx = Some(rx);
        let hwnd_raw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            // Ask daemon to reload first so it drops any open handle on `path`.
            let _ = ipc::send_command("RELOAD");
            let mut last_err = String::new();
            let mut ok = false;
            for attempt in 0..6 {
                if attempt > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(120));
                }
                match move_file_to_recycle_bin(&path) {
                    Ok(()) => {
                        ok = true;
                        break;
                    }
                    Err(e) => {
                        last_err = e;
                    }
                }
            }
            let _ = tx.send(if ok { Ok(path) } else { Err(last_err) });
            unsafe {
                let _ = PostMessageW(
                    HWND(hwnd_raw as *mut _),
                    WM_DELETE_DONE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }

    fn save_and_reload(&mut self, toast_msg: &str) {
        let _ = self.config.save();
        self.toast = Some(if self.telemetry.is_some() {
            toast_msg.to_string()
        } else {
            tr(self.lang).toast_saved_offline.to_string()
        });
        self.send_ipc_async_and_refresh("RELOAD", false);
        self.request_repaint();
    }

    /// Launches the background `tinyflow.exe` wallpaper daemon asynchronously so the UI thread
    /// never blocks or sleeps waiting for startup.
    fn ensure_daemon_running(&mut self) -> bool {
        self.send_ipc_async_and_refresh("RELOAD", true);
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
        let mut ready_mp4s = Vec::new();
        let mut to_convert = Vec::new();
        for p in paths {
            if !is_supported_video_file(Path::new(&p)) {
                continue;
            }
            if crate::player::transcode::needs_mp4_conversion(&p) {
                to_convert.push(p);
            } else {
                self.missing_paths.retain(|m| !m.eq_ignore_ascii_case(&p));
                self.config.add_to_library(&p);
                self.thumbs.request(&p);
                ready_mp4s.push(p);
            }
        }
        self.renderer
            .prune_thumbnails(&self.config.library, BRAND_ICON_KEY);
        self.thumbs.prune(&self.config.library);
        if ready_mp4s.is_empty() && to_convert.is_empty() {
            self.toast = Some(tr(self.lang).toast_unsupported.to_string());
            self.request_repaint();
            return;
        }

        let in_group_edit = self.editing_group && !self.config.active_group.is_empty();
        if !ready_mp4s.is_empty() {
            // Only prompt to create a compressed copy when the loaded MP4 is oversized enough to
            // risk high GPU/RAM usage and compressing at the target cap (default 2K) gives a real benefit.
            let check_preset = if self.config.import_resolution == ImportResolution::Original {
                ImportResolution::P1440
            } else {
                self.config.import_resolution
            };
            let prompt_candidate = ready_mp4s.iter().find_map(|p| {
                if crate::player::transcode::existing_copy_for_preset(Path::new(p), check_preset)
                    .is_some()
                {
                    return None;
                }
                crate::player::transcode::inspect_mp4_oversize(p, check_preset)
                    .map(|info| OversizePrompt {
                        path: p.clone(),
                        info,
                    })
            });
            if in_group_edit {
                let msg = tr(self.lang).toast_saved;
                self.save_and_reload(msg);
            } else if let Some(first) = ready_mp4s.first().cloned() {
                self.apply_video_to_target(first);
            }
            self.oversize_prompt = prompt_candidate;
            self.request_repaint();
        }

        if !to_convert.is_empty() {
            // Any imported non-MP4 format always converts at Original resolution by default
            // (and does NOT count as a compressed copy).
            let apply_first = ready_mp4s.is_empty() && !in_group_edit;
            self.start_mp4_convert_batch(
                to_convert,
                ImportResolution::Original,
                apply_first,
                true,
            );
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
        // Keep the live playback engine strictly MP4-focused: convert any legacy non-MP4 entry
        // at Original resolution first.
        if !is_mp4_file(Path::new(&path)) {
            self.start_mp4_convert_batch(vec![path], ImportResolution::Original, true, true);
            return;
        }
        if self
            .oversize_prompt
            .as_ref()
            .is_some_and(|pr| !pr.path.eq_ignore_ascii_case(&path))
        {
            self.oversize_prompt = None;
        }
        self.missing_paths.remove(&path);
        self.config.add_to_library(&path);
        self.thumbs.request(&path);
        self.config.manual_paused = false;
        self.config.video_path = path;
        let _ = self.config.save();
        if self.telemetry.is_some() {
            self.toast = Some(tr(self.lang).toast_saved.to_string());
            self.send_ipc_async_and_refresh("RELOAD", false);
        } else {
            self.toast = Some(tr(self.lang).toast_engine_started.to_string());
            self.send_ipc_async_and_refresh("RELOAD", true);
        }
        self.request_repaint();
    }

    fn start_mp4_convert_batch(
        &mut self,
        paths: Vec<String>,
        preset: ImportResolution,
        apply_first: bool,
        was_import: bool,
    ) {
        if paths.is_empty() {
            return;
        }
        if self.optimizing {
            self.toast = Some(tr(self.lang).toast_converting_mp4.to_string());
            self.request_repaint();
            return;
        }

        // Strict 1-copy-per-resolution check: reuse existing copies immediately without duplicating!
        let mut reused = Vec::new();
        let mut pending = Vec::new();
        for p in paths {
            if let Some(existing) =
                crate::player::transcode::existing_copy_for_preset(Path::new(&p), preset)
            {
                reused.push(existing);
            } else {
                pending.push(p);
            }
        }
        if !reused.is_empty() {
            let mut first_reused: Option<String> = None;
            for ex in reused {
                let ex_str = ex.to_string_lossy().to_string();
                self.missing_paths
                    .retain(|m| !m.eq_ignore_ascii_case(&ex_str));
                self.config.add_to_library(&ex_str);
                self.thumbs.request(&ex_str);
                if first_reused.is_none() {
                    first_reused = Some(ex_str);
                }
            }
            if pending.is_empty() {
                let msg = tr(self.lang).toast_copy_exists;
                if apply_first {
                    if let Some(first) = first_reused {
                        self.apply_video_to_target(first);
                        self.toast = Some(msg.to_string());
                        self.request_repaint();
                    }
                } else {
                    self.save_and_reload(msg);
                }
                return;
            }
        }
        let paths = pending;
        let (tx, rx) = mpsc::channel();
        let progress = crate::player::transcode::TranscodeProgress::new(paths.len() as u32);
        let first_name = paths
            .first()
            .and_then(|p| Path::new(p).file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("video")
            .to_string();
        let tag = preset.file_tag().to_ascii_uppercase();
        self.optimize_rx = Some(rx);
        self.optimize_progress = Some(Arc::clone(&progress));
        self.optimize_label = format!("{} → {} MP4", first_name, tag);
        self.wave_phase = 0.0;
        self.optimizing = true;
        unsafe {
            let _ = SetTimer(self.hwnd, TIMER_WAVE_ANIM, 50, None);
        }
        let s = tr(self.lang);
        self.toast = Some(if was_import {
            format!("{} ({})", s.toast_converting_mp4, tag)
        } else {
            format!("{} ({})", s.toast_optimizing, tag)
        });
        self.request_repaint();

        let hwnd_raw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let mut converted = Vec::new();
            let mut errors = Vec::new();
            for (idx, p) in paths.iter().enumerate() {
                match crate::player::transcode::transcode_to_mp4_with_progress(
                    p,
                    preset,
                    Some(&progress),
                    idx as u32,
                ) {
                    Ok(out) => converted.push(out),
                    Err(e) => errors.push(e),
                }
            }
            let _ = tx.send(TranscodeJobResult {
                converted,
                errors,
                apply_first,
                was_import,
            });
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
        self.optimize_progress = None;
        self.optimize_label.clear();
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_WAVE_ANIM);
        }
        let Some(rx) = self.optimize_rx.take() else {
            return;
        };
        if let Ok(job) = rx.try_recv() {
            let mut first_out: Option<String> = None;
            for out_path in job.converted {
                let out_str = out_path.to_string_lossy().to_string();
                self.copy_meta.remove(&out_str.to_ascii_lowercase());
                self.missing_paths
                    .retain(|m| !m.eq_ignore_ascii_case(&out_str));
                self.config.add_to_library(&out_str);
                self.thumbs.request(&out_str);
                if first_out.is_none() {
                    first_out = Some(out_str);
                }
            }
            if let Some(first) = first_out {
                let s = tr(self.lang);
                let ok_msg = if job.was_import {
                    s.toast_converted_ok
                } else {
                    s.toast_optimized_ok
                };
                // If an imported non-MP4 was just converted at Original resolution and is oversized
                // (e.g., 4K > 2K or >= 120 MB), gently prompt whether to also create a 2K copy.
                let prompt_after = if job.was_import {
                    let cap_preset = if self.config.import_resolution == ImportResolution::Original {
                        ImportResolution::P1440
                    } else {
                        self.config.import_resolution
                    };
                    if crate::player::transcode::existing_copy_for_preset(
                        Path::new(&first),
                        cap_preset,
                    )
                    .is_some()
                    {
                        None
                    } else {
                        crate::player::transcode::inspect_mp4_oversize(&first, cap_preset)
                            .map(|info| OversizePrompt {
                                path: first.clone(),
                                info,
                            })
                    }
                } else {
                    None
                };
                if job.apply_first {
                    self.apply_video_to_target(first);
                    self.oversize_prompt = prompt_after;
                    self.toast = Some(ok_msg.to_string());
                    self.request_repaint();
                } else {
                    self.oversize_prompt = prompt_after;
                    self.save_and_reload(ok_msg);
                }
            } else if let Some(err) = job.errors.into_iter().next() {
                self.toast = Some(err);
                self.request_repaint();
            }
        }
    }

    fn get_copy_hover_meta(&mut self, path: &str) -> String {
        let key = path.to_ascii_lowercase();
        if let Some(cached) = self.copy_meta.get(&key) {
            return cached.clone();
        }
        let size_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let (w, h) = crate::player::transcode::probe_video_dimensions(path).unwrap_or((0, 0));
        let formatted = crate::player::transcode::format_copy_meta(w, h, size_bytes);
        self.copy_meta.insert(key, formatted.clone());
        formatted
    }

    fn active_video_for_selected(&self) -> &str {
        &self.config.video_path
    }

    fn handle_click(&mut self) -> Option<DeferredUiTask> {
        let mx = self.mouse_x;
        let my = self.mouse_y;

        // When the open-source GitHub Star modal is open, clicks are strictly scoped to the modal.
        if self.star_prompt_open {
            let modal_action = self.hits.iter().rev().find_map(|h| {
                if !pt_in_rect(mx, my, h.rect) {
                    return None;
                }
                match h.action {
                    Action::StarPromptAccept
                    | Action::StarPromptLater
                    | Action::StarPromptDismiss => Some(h.action.clone()),
                    _ => None,
                }
            });
            if let Some(act) = modal_action {
                self.handle_star_modal_action(act);
            } else if self
                .star_modal_rect
                .is_some_and(|rc| !pt_in_rect(mx, my, rc))
            {
                self.handle_star_modal_action(Action::StarPromptLater);
            }
            return None;
        }

        // When the floating themed card context menu is open, clicks are strictly scoped to it:
        // clicking an enabled item runs it, clicking inside the menu (separator/disabled) keeps it
        // open, and clicking anywhere outside dismisses the menu without activating cards underneath.
        if let Some(menu_rc) = self.card_menu.as_ref().map(|m| m.rect) {
            let menu_cmd = self.hits.iter().rev().find_map(|h| {
                if !pt_in_rect(mx, my, h.rect) {
                    return None;
                }
                match h.action {
                    Action::CardMenuExec(cmd) => Some(cmd),
                    _ => None,
                }
            });
            if let Some(cmd) = menu_cmd {
                self.handle_card_menu_cmd(cmd);
            } else if !pt_in_rect(mx, my, menu_rc) {
                self.card_menu = None;
                self.last_hover_idx = None;
                self.request_repaint();
            }
            return None;
        }

        let hit = self
            .hits
            .iter()
            .rev()
            .find(|h| pt_in_rect(mx, my, h.rect))
            .map(|h| h.action.clone());

        let Some(action) = hit else {
            if self.active_info.is_some() {
                self.active_info = None;
                self.request_repaint();
            }
            return None;
        };

        if !matches!(action, Action::ToggleInfo(_, _, _)) {
            self.active_info = None;
        }

        let s = tr(self.lang);
        match action {
            Action::SelectTab(tab) => {
                if self.tab != tab {
                    self.tab = tab;
                    self.scroll_y = 0.0;
                    self.toast = None;
                    if tab == Tab::Power {
                        self.running_apps = enumerate_running_window_apps();
                    }
                    self.request_repaint();
                }
            }
            Action::SetLanguage(setting) => self.apply_language(setting),
            Action::SetUiTheme(style) => {
                self.config.ui_theme = style;
                self.palette = ThemePalette::from_system_with_style(style);
                self.save_and_reload(s.toast_saved);
            }
            Action::SetUiLayout(layout) => {
                if self.config.ui_layout != layout {
                    self.config.ui_layout = layout;
                    self.scroll_y = 0.0;
                    self.card_menu = None;
                    self.save_and_reload(s.toast_saved);
                }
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
                let pool = self.config.manual_next_pool();
                let cur = self.active_video_for_selected().to_string();
                let mut sched = PlaylistScheduler::new();
                if let Some(next) = sched.pick_next(&pool, &cur, self.config.playlist_order) {
                    self.apply_video_to_target(next);
                    self.toast = Some(s.toast_switched_next.to_string());
                    self.request_repaint();
                } else {
                    self.send_ipc_async_and_refresh("NEXT", false);
                    self.toast = Some(s.toast_switched_next.to_string());
                    self.request_repaint();
                }
            }
            Action::RemoveLibraryVideo(path) => {
                self.config.remove_from_library(&path);
                self.copy_meta.remove(&path.to_ascii_lowercase());
                self.missing_paths.retain(|m| !m.eq_ignore_ascii_case(&path));
                self.renderer
                    .prune_thumbnails(&self.config.library, BRAND_ICON_KEY);
                self.thumbs.prune(&self.config.library);
                self.save_and_reload(s.toast_saved);
            }
            Action::CleanMissingVideos => {
                let removed = self.config.prune_missing_library();
                self.refresh_missing_paths();
                self.renderer
                    .prune_thumbnails(&self.config.library, BRAND_ICON_KEY);
                self.thumbs.prune(&self.config.library);
                if removed > 0 {
                    self.save_and_reload(s.toast_cleaned_missing);
                } else {
                    self.request_repaint();
                }
            }
            Action::ConfirmCompressPrompt => {
                if let Some(prompt) = self.oversize_prompt.take() {
                    let target = if self.config.import_resolution == ImportResolution::Original {
                        ImportResolution::P1440
                    } else {
                        self.config.import_resolution
                    };
                    self.start_mp4_convert_batch(vec![prompt.path], target, true, false);
                }
            }
            Action::DismissCompressPrompt => {
                self.oversize_prompt = None;
                self.request_repaint();
            }
            Action::SetScaleMode(m) => {
                self.config.scale_mode = m;
                self.save_and_reload(s.toast_saved);
            }
            Action::SetCoverOffsetX(v) => {
                let active_path = self.config.video_path.clone();
                if !active_path.is_empty() {
                    self.config.set_cover_offset_for(&active_path, v);
                    self.save_and_reload(s.toast_saved);
                }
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
                if !self.installing {
                    self.installing = true;
                    let autostart = self.config.autostart;
                    let relaunch = self.telemetry.is_some();
                    let (tx, rx) = mpsc::channel();
                    self.install_rx = Some(rx);
                    let hwnd_raw = self.hwnd.0 as isize;
                    std::thread::spawn(move || {
                        let res = install_self(autostart, relaunch);
                        let _ = tx.send(res);
                        unsafe {
                            let _ = PostMessageW(
                                HWND(hwnd_raw as *mut _),
                                WM_INSTALL_DONE,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    });
                    self.request_repaint();
                }
            }
            Action::DismissInstallBanner => {
                self.config.dismiss_install_banner = true;
                let _ = self.config.save();
                self.request_repaint();
            }
            Action::OpenInstallFolder => open_install_folder(),
            Action::OpenReleases => open_releases_page(),
            Action::OpenGithubStar => {
                open_github_star_page();
                self.config.star_prompt_dismissed = true;
                self.star_prompt_open = false;
                self.star_modal_rect = None;
                self.save_and_reload(s.toast_star_thanks);
            }
            Action::ShareProject => {
                if copy_text_to_clipboard(GITHUB_REPO_URL) {
                    self.toast = Some(s.toast_share_copied.to_string());
                    self.request_repaint();
                }
            }
            Action::StarPromptAccept | Action::StarPromptLater | Action::StarPromptDismiss => {
                self.handle_star_modal_action(action);
            }
            Action::ReattachDesktop => {
                self.send_ipc_async_and_refresh("REATTACH", false);
                self.toast = Some(s.toast_reattached.to_string());
                self.request_repaint();
            }
            Action::TrimVram => {
                self.send_ipc_async_and_refresh("TRIM", false);
                self.toast = Some(s.toast_trimmed.to_string());
                self.request_repaint();
            }
            Action::QuitDaemon => {
                let _ = ipc::send_command("QUIT");
                unsafe {
                    PostQuitMessage(0);
                }
            }
            Action::ToggleInfo(text, ax, ay) => {
                let same = self
                    .active_info
                    .as_ref()
                    .is_some_and(|(cur, _, _)| cur == &text);
                if same {
                    self.active_info = None;
                } else {
                    self.active_info = Some((text, ax, ay));
                }
                self.request_repaint();
            }
            Action::OpenCardMenu(path, ax, ay) => {
                self.open_card_context_menu(path, ax, ay);
            }
            Action::CardMenuExec(cmd) => {
                self.handle_card_menu_cmd(cmd);
            }
        }
        None
    }

    fn handle_star_modal_action(&mut self, action: Action) {
        let s = tr(self.lang);
        let live_secs = self
            .telemetry
            .as_ref()
            .map(|t| t.usage_seconds)
            .unwrap_or(0);
        match action {
            Action::StarPromptAccept => {
                open_github_star_page();
                self.config.usage_seconds = self.config.usage_seconds.max(live_secs);
                self.config.star_prompt_dismissed = true;
                self.star_prompt_open = false;
                self.star_modal_rect = None;
                self.last_hover_idx = None;
                self.save_and_reload(s.toast_star_thanks);
            }
            Action::StarPromptLater => {
                self.config.snooze_star_prompt(live_secs);
                self.star_prompt_open = false;
                self.star_modal_rect = None;
                self.last_hover_idx = None;
                let _ = self.config.save();
                self.send_ipc_async_and_refresh("RELOAD", false);
                self.request_repaint();
            }
            Action::StarPromptDismiss => {
                self.config.usage_seconds = self.config.usage_seconds.max(live_secs);
                self.config.star_prompt_dismissed = true;
                self.star_prompt_open = false;
                self.star_modal_rect = None;
                self.last_hover_idx = None;
                let _ = self.config.save();
                self.send_ipc_async_and_refresh("RELOAD", false);
                self.request_repaint();
            }
            _ => {}
        }
    }

    fn recover_renderer(&mut self) {
        let mut cr = RECT::default();
        let dpi = unsafe {
            let _ = GetClientRect(self.hwnd, &mut cr);
            GetDpiForWindow(self.hwnd).max(96) as f32
        };
        let w_px = (cr.right - cr.left).max(64) as u32;
        let h_px = (cr.bottom - cr.top).max(64) as u32;
        if let Ok(mut fresh) = D2DRenderer::new(self.hwnd, w_px, h_px, dpi, self.lang) {
            if let Some(bgra) = render_app_icon_bgra(64) {
                fresh.upload_thumbnail(BRAND_ICON_KEY, 64, 64, &bgra);
            }
            self.renderer = fresh;
            self.thumbs.prune(&[]);
            for path in &self.config.library {
                if !self.missing_paths.contains(path) {
                    self.thumbs.request(path);
                }
            }
            self.request_repaint();
        }
    }

    fn render(&mut self) {
        for img in self.thumbs.poll_ready() {
            self.renderer
                .upload_thumbnail(&img.path, img.width, img.height, &img.bgra);
        }

        let w = self.renderer.width_dip();
        let h = self.renderer.height_dip();
        let body_top = 0.0f32;
        let body_bottom = (h - H_STATUS).max(body_top + 80.0);
        let body_h = body_bottom - body_top;
        self.body_bounds = (body_top, body_bottom);
        let nav_w = compute_nav_width(w);

        self.hits.clear();
        self.library_items.clear();
        self.cover_preview = None;
        self.cover_input_rect = None;
        self.renderer.begin_frame();
        self.renderer
            .draw_ambient_flow_backdrop(w, h, nav_w, body_bottom, &self.palette);

        self.draw_nav_rail(nav_w, body_bottom);
        let shell_hit_count = self.hits.len();

        let clip = D2D_RECT_F {
            left: nav_w + 1.0,
            top: body_top,
            right: w,
            bottom: body_bottom,
        };
        unsafe {
            self.renderer.dc.PushAxisAlignedClip(
                &clip,
                windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_ALIASED,
            );
        }

        let (content_x, content_w) = compute_content_area(w, nav_w);
        let y_start = body_top + PAGE_PAD_TOP - self.scroll_y;
        let y_body = if self.optimizing {
            self.draw_flow_progress_card(content_x, y_start, content_w)
        } else {
            y_start
        };
        let s = tr(self.lang);
        let end_y = match self.tab {
            Tab::Wallpapers => {
                let y_p = self.draw_page_header(
                    content_x,
                    y_body,
                    content_w,
                    s.tab_wallpapers,
                    None,
                );
                self.draw_wallpapers_page(content_x, y_p, content_w)
            }
            Tab::Playback => {
                let y_p = self.draw_page_header(
                    content_x,
                    y_body,
                    content_w,
                    s.tab_playback,
                    None,
                );
                self.draw_playback_page_legacy(content_x, y_p, content_w)
            }
            Tab::Power => {
                let y_p = self.draw_page_header(
                    content_x,
                    y_body,
                    content_w,
                    s.tab_power,
                    None,
                );
                self.draw_power_page_legacy(content_x, y_p, content_w)
            }
            Tab::System => {
                let y_p = self.draw_page_header(
                    content_x,
                    y_body,
                    content_w,
                    s.tab_system,
                    None,
                );
                self.draw_system_diag_page(content_x, y_p, content_w)
            }
        };

        // Clip all scrolled-body hit regions strictly to `[nav_w + 1, body_top]..[w, body_bottom]`
        // so invisible controls scrolled under the nav rail or status bar never hijack shell clicks!
        clip_hit_regions_to_viewport(
            &mut self.hits,
            shell_hit_count,
            nav_w + 1.0,
            body_top,
            w,
            body_bottom,
        );

        let total_h = (end_y - y_start) + 20.0;
        self.max_scroll = (total_h - body_h).max(0.0);
        let mut scroll_clamped = false;
        if self.scroll_y > self.max_scroll {
            self.scroll_y = self.max_scroll;
            scroll_clamped = true;
        }

        if self.max_scroll > 4.0 {
            let track_top = body_top + 6.0;
            let track_h = (body_h - 12.0).max(24.0);
            let thumb_h = ((body_h / total_h) * track_h).clamp(28.0, track_h);
            let travel = (track_h - thumb_h).max(1.0);
            let thumb_y = track_top + (self.scroll_y / self.max_scroll) * travel;
            let track_rect = rect(w - 13.0, track_top, w - 1.0, track_top + track_h);
            self.scrollbar = Some(ScrollbarGeom {
                track_rect,
                thumb_top: thumb_y,
                thumb_h,
            });
            let active = self.dragging_scrollbar || self.scrollbar_hovered;
            if active {
                // Subtle Fluent hover trough
                self.renderer.fill_round_rect(
                    rect(w - 10.0, track_top, w - 2.0, track_top + track_h),
                    4.0,
                    rgba(148, 163, 184, if self.palette.dark { 0.14 } else { 0.16 }),
                );
                self.renderer.fill_round_rect(
                    rect(w - 9.0, thumb_y, w - 2.5, thumb_y + thumb_h),
                    3.25,
                    if self.dragging_scrollbar {
                        self.palette.accent
                    } else {
                        self.palette.text_secondary
                    },
                );
            } else {
                self.renderer.fill_round_rect(
                    rect(w - 7.5, thumb_y, w - 3.0, thumb_y + thumb_h),
                    2.25,
                    self.palette.control_border,
                );
            }
        } else {
            self.scrollbar = None;
            self.dragging_scrollbar = false;
            self.scrollbar_hovered = false;
        }

        unsafe {
            self.renderer.dc.PopAxisAlignedClip();
        }

        self.draw_status_bar(w, h);
        self.draw_wallpaper_drag_ghost(w, h);
        self.draw_info_popover(w, h);
        self.draw_card_context_menu(w, h);
        self.draw_star_prompt_modal(w, h);
        let device_lost = self.renderer.end_frame();
        if device_lost {
            self.recover_renderer();
        } else if scroll_clamped {
            // Re-render once with the newly clamped scroll_y so content, hits, and thumb stay aligned.
            self.request_repaint();
        }
    }

    fn commit_wallpaper_reorder(&mut self, from: usize, to: usize) {
        if !reorder_library_item(&mut self.config.library, from, to) {
            return;
        }
        // If an active custom group is selected and contains the reordered wallpaper,
        // keep the active group's playback order synced with the new visual library order.
        if let Some(moved_path) = self.config.library.get(to).cloned() {
            if let Some(group) = self
                .config
                .groups
                .iter_mut()
                .find(|g| g.name == self.config.active_group)
            {
                if group
                    .videos
                    .iter()
                    .any(|v| v.eq_ignore_ascii_case(&moved_path))
                {
                    let lib_order = &self.config.library;
                    group.videos.sort_by_key(|v| {
                        lib_order
                            .iter()
                            .position(|l| l.eq_ignore_ascii_case(v))
                            .unwrap_or(usize::MAX)
                    });
                }
            }
        }
        let _ = self.config.save();
        self.send_ipc_async_and_refresh("RELOAD", false);
    }

    fn draw_wallpaper_drag_ghost(&self, win_w: f32, win_h: f32) {
        let Some(ref drag) = self.drag_wallpaper else {
            return;
        };
        if !drag.active {
            return;
        }
        let p = self.palette;
        let gw = drag.item_w.min(win_w - 24.0).max(120.0);
        let gh = drag.item_h.min(180.0).max(48.0);
        let gx = (self.mouse_x - drag.grab_dx).clamp(8.0, (win_w - gw - 8.0).max(8.0));
        let gy = (self.mouse_y - drag.grab_dy).clamp(8.0, (win_h - gh - 8.0).max(8.0));
        let grc = rect(gx, gy, gx + gw, gy + gh);

        // Soft lifted drop shadow
        self.renderer.fill_round_rect(
            rect(gx + 3.0, gy + 5.0, gx + gw + 5.0, gy + gh + 8.0),
            9.5,
            rgba(0, 0, 0, if p.dark { 0.45 } else { 0.24 }),
        );
        self.renderer
            .fill_round_rect(grc, 8.5, rgba(16, 22, 34, if p.dark { 0.90 } else { 0.88 }));

        let is_list_shape = gh <= 72.0 && gw > gh * 3.0;
        if is_list_shape {
            let thumb_rc = rect(gx + 10.0, gy + 6.0, gx + 10.0 + 82.0, gy + gh - 6.0);
            let _ = self
                .renderer
                .draw_thumbnail_rounded(&drag.path, thumb_rc, 5.0, false, false);
            let title = Path::new(&drag.path)
                .file_stem()
                .and_then(|n| n.to_str())
                .filter(|n| !n.is_empty())
                .unwrap_or(&drag.path);
            self.renderer.draw_text(
                title,
                rect(thumb_rc.right + 10.0, gy + 8.0, gx + gw - 12.0, gy + gh - 8.0),
                &self.renderer.font_body_semi,
                rgba(248, 250, 252, 0.98),
                false,
                false,
                true,
            );
        } else {
            let inner = rect(gx + 2.0, gy + 2.0, gx + gw - 2.0, gy + gh - 2.0);
            let _ = self
                .renderer
                .draw_thumbnail_rounded(&drag.path, inner, 7.5, true, false);
            let fname = Path::new(&drag.path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&drag.path);
            self.renderer.draw_text(
                fname,
                rect(gx + 8.0, gy + gh - 26.0, gx + gw - 8.0, gy + gh - 4.0),
                &self.renderer.font_small,
                rgba(248, 250, 252, 0.98),
                false,
                false,
                true,
            );
        }

        self.renderer
            .stroke_round_rect(grc, 8.5, p.accent, 2.0);
    }

    fn draw_flow_progress_card(&self, x: f32, y: f32, w: f32) -> f32 {
        let p = self.palette;
        let card_h = 48.0;
        let crc = rect(x, y, x + w, y + card_h);
        self.renderer.fill_glass(crc, 8.0, p.card_bg, p.glass_rim);
        self.renderer
            .stroke_round_rect(crc, 8.0, p.card_border, 1.0);

        let (frac, idx, total) = self
            .optimize_progress
            .as_ref()
            .map(|pr| {
                (
                    pr.fraction(),
                    pr.file_idx.load(Ordering::Relaxed),
                    pr.file_total.load(Ordering::Relaxed),
                )
            })
            .unwrap_or((0.0, 1, 1));
        let pct = (frac * 100.0).round().clamp(0.0, 100.0) as u32;

        let title = if total > 1 {
            format!("{}  ({}/{})", self.optimize_label, idx, total)
        } else {
            self.optimize_label.clone()
        };
        self.renderer.draw_text(
            &title,
            rect(x + 12.0, y + 4.0, x + w - 58.0, y + 22.0),
            &self.renderer.font_small,
            p.text_primary,
            false,
            false,
            true,
        );
        self.renderer.draw_text(
            &format!("{}%", pct),
            rect(x + w - 56.0, y + 4.0, x + w - 12.0, y + 22.0),
            &self.renderer.font_body_semi,
            p.accent,
            false,
            true,
            true,
        );

        let track = rect(x + 12.0, y + 24.0, x + w - 12.0, y + 40.0);
        self.renderer
            .draw_flow_progress(track, frac, self.wave_phase, &p);

        y + card_h + 8.0
    }

    fn draw_nav_rail(&mut self, nav_w: f32, rail_bottom: f32) {
        let p = self.palette;
        let s = tr(self.lang);
        let expanded = nav_w >= NAV_W;

        // 1. Brand area (56px)
        if expanded {
            if p.ambient_waves {
                self.renderer.fill_circle(
                    28.0,
                    26.0,
                    15.0,
                    D2D1_COLOR_F {
                        a: if p.dark { 0.14 } else { 0.10 },
                        ..p.accent_end
                    },
                );
            }
            let logo_rc = rect(16.0, 14.0, 40.0, 38.0);
            if !self.renderer.draw_bitmap_fit(BRAND_ICON_KEY, logo_rc) {
                self.renderer.fill_circle(28.0, 26.0, 7.0, p.accent);
            }
            self.renderer.draw_text(
                "TinyFlow",
                rect(48.0, 9.0, nav_w - 10.0, 29.0),
                &self.renderer.font_title,
                p.text_primary,
                false,
                false,
                true,
            );
            let ver_lbl = format!("v{}", APP_VERSION);
            let ver_w = (estimate_text_width_dip(&ver_lbl) + 12.0).clamp(46.0, nav_w - 58.0);
            let ver_rc = rect(48.0, 31.0, 48.0 + ver_w, 48.0);
            self.renderer.fill_round_rect(ver_rc, R_INNER, p.mint_soft);
            self.renderer.draw_text(
                &ver_lbl,
                ver_rc,
                &self.renderer.font_caption,
                p.mint_text,
                true,
                false,
                true,
            );
        } else {
            let cx = nav_w * 0.5;
            let logo_rc = rect(cx - 12.0, 16.0, cx + 12.0, 40.0);
            if !self.renderer.draw_bitmap_fit(BRAND_ICON_KEY, logo_rc) {
                self.renderer.fill_circle(cx, 28.0, 7.0, p.accent);
            }
        }

        // 2. Navigation items (4 tabs)
        let nav_items = [
            (Tab::Wallpapers, "\u{E8B9}", s.tab_wallpapers),
            (Tab::Playback, "\u{E768}", s.tab_playback),
            (Tab::Power, "\u{E945}", s.tab_power),
            (Tab::System, "\u{E713}", s.tab_system),
        ];
        let mut ny = 64.0f32;
        for (tab, glyph, label) in nav_items {
            let item_rc = rect(SP_2, ny, nav_w - SP_2, ny + NAV_ITEM_H);
            let active = self.tab == tab;
            let hov = pt_in_rect(self.mouse_x, self.mouse_y, item_rc);

            if active {
                let sel_bg = D2D1_COLOR_F {
                    a: (p.nav_hover.a * 1.6).clamp(0.08, 0.28),
                    ..p.nav_hover
                };
                self.renderer.fill_round_rect(item_rc, R_CTRL, sel_bg);
                let cy = (item_rc.top + item_rc.bottom) * 0.5;
                self.renderer.fill_round_rect_gradient(
                    rect(item_rc.left + 2.0, cy - 8.0, item_rc.left + 5.0, cy + 8.0),
                    1.5,
                    p.accent_start,
                    p.accent_mid,
                    p.accent_end,
                );
            } else if hov {
                self.renderer.fill_round_rect(item_rc, R_CTRL, p.nav_hover);
            }

            if expanded {
                let icon_rc = rect(item_rc.left + 12.0, item_rc.top, item_rc.left + 32.0, item_rc.bottom);
                self.renderer.draw_text(
                    glyph,
                    icon_rc,
                    &self.renderer.font_icon,
                    if active { p.accent } else { p.text_secondary },
                    true,
                    false,
                    true,
                );
                let text_rc = rect(item_rc.left + 40.0, item_rc.top, item_rc.right - 8.0, item_rc.bottom);
                self.renderer.draw_text(
                    label,
                    text_rc,
                    if active {
                        &self.renderer.font_body_semi
                    } else {
                        &self.renderer.font_body
                    },
                    p.text_primary,
                    false,
                    false,
                    true,
                );
            } else {
                self.renderer.draw_text(
                    glyph,
                    item_rc,
                    &self.renderer.font_icon,
                    if active { p.accent } else { p.text_secondary },
                    true,
                    false,
                    true,
                );
            }
            self.hits.push(HitRegion {
                rect: item_rc,
                action: Action::SelectTab(tab),
            });
            ny += NAV_ITEM_H + SP_1;
        }

        // 3. Bottom Engine Card
        if expanded {
            let card_h = 96.0;
            let card_rc = rect(SP_2, (rail_bottom - SP_2 - card_h).max(ny + 8.0), nav_w - SP_2, rail_bottom - SP_2);
            self.draw_card(card_rc);
            let cx = card_rc.left + 10.0;
            let cr = card_rc.right - 10.0;

            if let Some(ref t) = self.telemetry {
                let (st, res_fps) = if let Some(ref m) = t.primary {
                    (
                        m.state.as_str(),
                        format!("{}×{} · {:.0}fps", m.width, m.height, m.fps),
                    )
                } else {
                    ("Idle", "—".to_string())
                };
                let dot_col = state_color(&p, st);
                self.renderer.fill_circle(
                    cx + 5.0,
                    card_rc.top + 19.0,
                    6.0,
                    D2D1_COLOR_F { a: 0.22, ..dot_col },
                );
                self.renderer.fill_circle(cx + 5.0, card_rc.top + 19.0, 3.5, dot_col);
                self.renderer.draw_text(
                    st,
                    rect(cx + 15.0, card_rc.top + 10.0, cr, card_rc.top + 28.0),
                    &self.renderer.font_body_semi,
                    p.text_primary,
                    false,
                    false,
                    true,
                );
                self.renderer.draw_text(
                    &res_fps,
                    rect(cx, card_rc.top + 30.0, cr, card_rc.top + 48.0),
                    &self.renderer.font_small,
                    p.text_secondary,
                    false,
                    false,
                    true,
                );

                let btn_top = card_rc.bottom - 10.0 - H_CTRL;
                let quit_rc = rect(cr - H_CTRL, btn_top, cr, card_rc.bottom - 10.0);
                let pause_rc = rect(cx, btn_top, cr - H_CTRL - 6.0, card_rc.bottom - 10.0);
                let (pause_icon, pause_lbl) = if self.config.manual_paused {
                    ("\u{E768}", s.btn_resume)
                } else {
                    ("\u{E769}", s.btn_pause)
                };
                self.draw_button_v2(
                    pause_rc,
                    Some(pause_icon),
                    pause_lbl,
                    ButtonKind::Secondary,
                    Action::ToggleManualPause,
                );
                self.draw_icon_button(quit_rc, "\u{E7E8}", true, Action::QuitDaemon);
            } else {
                self.renderer
                    .fill_circle(cx + 5.0, card_rc.top + 19.0, 3.5, p.text_secondary);
                self.renderer.draw_text(
                    s.lbl_nav_engine,
                    rect(cx + 15.0, card_rc.top + 10.0, cr, card_rc.top + 28.0),
                    &self.renderer.font_body_semi,
                    p.text_secondary,
                    false,
                    false,
                    true,
                );
                self.renderer.draw_text(
                    "—",
                    rect(cx, card_rc.top + 30.0, cr, card_rc.top + 48.0),
                    &self.renderer.font_small,
                    p.text_secondary,
                    false,
                    false,
                    true,
                );
                let btn_top = card_rc.bottom - 10.0 - H_CTRL;
                self.draw_button_v2(
                    rect(cx, btn_top, cr, card_rc.bottom - 10.0),
                    Some("\u{E768}"),
                    s.btn_start_engine,
                    ButtonKind::Primary,
                    Action::StartDaemon,
                );
            }
        } else {
            let cx = nav_w * 0.5;
            if let Some(ref t) = self.telemetry {
                let st = t.primary.as_ref().map(|m| m.state.as_str()).unwrap_or("Idle");
                let dot_col = state_color(&p, st);
                self.renderer.fill_circle(
                    cx,
                    rail_bottom - 94.0,
                    6.4,
                    D2D1_COLOR_F { a: 0.24, ..dot_col },
                );
                self.renderer.fill_circle(cx, rail_bottom - 94.0, 3.6, dot_col);
                let pause_glyph = if self.config.manual_paused {
                    "\u{E768}"
                } else {
                    "\u{E769}"
                };
                self.draw_icon_button(
                    rect(cx - 16.0, rail_bottom - 80.0, cx + 16.0, rail_bottom - 48.0),
                    pause_glyph,
                    false,
                    Action::ToggleManualPause,
                );
                self.draw_icon_button(
                    rect(cx - 16.0, rail_bottom - 42.0, cx + 16.0, rail_bottom - 10.0),
                    "\u{E7E8}",
                    true,
                    Action::QuitDaemon,
                );
            } else {
                self.renderer
                    .fill_circle(cx, rail_bottom - 58.0, 3.6, p.text_secondary);
                self.draw_icon_button(
                    rect(cx - 16.0, rail_bottom - 44.0, cx + 16.0, rail_bottom - 12.0),
                    "\u{E768}",
                    false,
                    Action::StartDaemon,
                );
            }
        }
    }

    fn draw_page_header(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        title: &str,
        primary: Option<(&str, &str, ButtonKind, Action)>,
    ) -> f32 {
        let p = self.palette;
        let hdr_h = 36.0;
        let btn_w = primary
            .as_ref()
            .map(|(_, lbl, _, _)| (estimate_text_width_dip(lbl) + 42.0).clamp(108.0, 190.0))
            .unwrap_or(0.0);
        let title_right = if btn_w > 0.0 {
            x + w - btn_w - SP_3
        } else {
            x + w
        };
        self.renderer.draw_text(
            title,
            rect(x, y, title_right, y + hdr_h),
            &self.renderer.font_display,
            p.text_primary,
            false,
            false,
            true,
        );
        if let Some((icon, lbl, kind, act)) = primary {
            let brc = rect(x + w - btn_w, y + 3.0, x + w, y + 3.0 + H_CTRL);
            self.draw_button_v2(brc, Some(icon), lbl, kind, act);
        }
        y + hdr_h + SP_4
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

        let active_path = self.active_video_for_selected().to_string();
        let lib = self.config.library.clone();

        // Pre-measure the Video Groups section so Monitor/Import + Video Groups share ONE unified glass card
        let show_groups = !lib.is_empty() || !self.config.groups.is_empty();
        let has_active_group = show_groups
            && !self.config.active_group.is_empty()
            && self.config.active_group_ref().is_some();
        let tab_start_x = x + 66.0;
        let tab_max_x = x + w - 10.0;
        let mut tab_items: Vec<(String, Action, bool, bool)> = Vec::new();
        let mut tabs_h = 0.0f32;
        let mut grp_h = 0.0f32;
        if show_groups {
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
                let cw = (estimate_text_width_dip(lbl) + 20.0).clamp(52.0, 148.0);
                if measure_x > tab_start_x && measure_x + cw > tab_max_x {
                    measure_x = tab_start_x;
                    tab_rows += 1;
                }
                measure_x += cw + 5.0;
            }

            tabs_h = 12.0 + tab_rows as f32 * 24.0 + (tab_rows.saturating_sub(1) as f32 * 4.0);
            grp_h = if has_active_group {
                tabs_h + 36.0 + 34.0
            } else {
                tabs_h
            };
        }

        // Unified Top Control Card: Monitor selector + MultiMonitor + Import, plus Video Groups below divider
        let top_card_h = 42.0 + grp_h;
        let bar_rc = rect(x, y, x + w, y + top_card_h);
        self.renderer.fill_glass(bar_rc, 8.0, p.card_bg, p.glass_rim);
        self.renderer.stroke_round_rect(
            bar_rc,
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

        let primary_mon = self.telemetry.as_ref().and_then(|t| t.primary.as_ref());
        let right_reserved = 112.0;

        if let (Some(tele), Some(m)) = (self.telemetry.as_ref(), primary_mon) {
            let avail = (w - right_reserved - 8.0).clamp(120.0, 320.0);
            let mrc = rect(x + 8.0, y + 6.0, x + 8.0 + avail, y + 36.0);
            self.renderer.fill_round_rect(mrc, 6.0, p.mint_soft);
            self.renderer.stroke_round_rect(mrc, 6.0, p.accent, 1.2);
            self.renderer
                .fill_circle(x + 19.0, y + 21.0, 3.6, state_color(&p, &m.state));
            let lbl = format!(
                "{}×{} · {:.0} fps · RAM {:.0}M · VRAM {:.0}M",
                m.width, m.height, m.fps, tele.working_set_mb, tele.vram_mb
            );
            self.renderer.draw_text(
                &lbl,
                rect(x + 27.0, y + 6.0, x + 8.0 + avail - 6.0, y + 36.0),
                &self.renderer.font_small,
                p.text_primary,
                false,
                false,
                true,
            );
        } else {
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
        }

        self.draw_button(
            rect(x + w - 104.0, y + 7.0, x + w - 8.0, y + 35.0),
            s.btn_import,
            true,
            Action::ImportVideo,
        );
        y += 42.0;

        // Integrated Video Groups section inside the same unified top glass card
        if show_groups {
            self.draw_divider(x, y, w);

            // Row 1: "视频组" label + Single + named group chips + "+ 新建组"
            self.renderer.draw_text(
                s.lbl_group_bar,
                rect(x + 10.0, y + 6.0, x + 64.0, y + 30.0),
                &self.renderer.font_body_semi,
                p.text_primary,
                false,
                false,
                true,
            );

            let mut cx_tab = tab_start_x;
            let mut cy_tab = y + 6.0;
            for (lbl, act, is_sel, is_new) in tab_items {
                let cw = (estimate_text_width_dip(&lbl) + 20.0).clamp(52.0, 148.0);
                if cx_tab > tab_start_x && cx_tab + cw > tab_max_x {
                    cx_tab = tab_start_x;
                    cy_tab += 28.0;
                }
                let brc = rect(cx_tab, cy_tab, cx_tab + cw, cy_tab + 24.0);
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
                        if hov { p.card_hover } else { p.mint_soft },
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
                cx_tab += cw + 5.0;
            }

            if has_active_group {
                let r2y = y + tabs_h;
                self.draw_divider(x, r2y, w);

                // Row 2: Unified Order segmented track (Sequential / Random) on left;
                // grouped Playback cluster (Edit / Play / Next) | Management cluster (Clear / Delete) on right.
                let order_opts = [
                    (s.opt_order_seq, PlaylistOrder::Sequential),
                    (s.opt_order_rand, PlaylistOrder::Random),
                ];
                let seg_w = ((w * 0.24).clamp(112.0, 144.0)).min((w - 280.0).max(96.0));
                let seg_rc = rect(x + 10.0, r2y + 6.0, x + 10.0 + seg_w, r2y + 30.0);
                self.renderer.fill_round_rect(seg_rc, 6.0, p.control_bg);
                self.renderer
                    .stroke_round_rect(seg_rc, 6.0, p.control_border, 0.9);
                let cell_w = (seg_w - 4.0) * 0.5;
                for (i, (olbl, oval)) in order_opts.iter().enumerate() {
                    let cx = seg_rc.left + 2.0 + i as f32 * cell_w;
                    let brc = rect(cx, seg_rc.top + 2.0, cx + cell_w, seg_rc.bottom - 2.0);
                    let active = self.config.playlist_order == *oval;
                    let hov = pt_in_rect(self.mouse_x, self.mouse_y, brc);
                    if active {
                        self.renderer.fill_round_rect_gradient(
                            brc,
                            4.5,
                            p.accent_start,
                            p.accent_mid,
                            p.accent_end,
                        );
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
                        if hov {
                            self.renderer.fill_round_rect(brc, 4.5, p.card_hover);
                        }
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
                }

                // Right-aligned action clusters with responsive scaling so they never collide on narrow windows
                let avail_right = (w - 20.0 - seg_w - 12.0).max(220.0);
                let base_w = 74.0 + 68.0 + 60.0 + 44.0 + 44.0 + 4.0 * 3.0 + 13.0; // 315px
                let k = (avail_right / base_w).min(1.0);
                let del_w = (44.0 * k).round();
                let clr_w = (44.0 * k).round();
                let next_w = (60.0 * k).round();
                let play_w = (68.0 * k).round();
                let edit_w = (74.0 * k).round();
                let del_l = x + w - 10.0 - del_w;
                let clr_l = del_l - 4.0 - clr_w;
                let sep_x = clr_l - 7.0;
                let next_l = sep_x - 7.0 - next_w;
                let play_l = next_l - 4.0 - play_w;
                let edit_l = play_l - 4.0 - edit_w;

                // Subtle vertical separator between playback actions and destructive actions
                self.renderer
                    .draw_line(sep_x, r2y + 10.0, sep_x, r2y + 26.0, p.divider, 1.0);

                // Edit/Pick-order toggle button (highlighted teal when actively checking videos in order)
                let edit_rc = rect(edit_l, r2y + 6.0, edit_l + edit_w, r2y + 30.0);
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
                    rect(play_l, r2y + 6.0, play_l + play_w, r2y + 30.0),
                    s.btn_group_play,
                    !self.editing_group,
                    Action::PlayActiveGroup,
                );
                self.draw_button(
                    rect(next_l, r2y + 6.0, next_l + next_w, r2y + 30.0),
                    s.btn_next_now,
                    false,
                    Action::NextInGroup,
                );
                self.draw_button(
                    rect(clr_l, r2y + 6.0, clr_l + clr_w, r2y + 30.0),
                    s.btn_group_clear,
                    false,
                    Action::ClearActiveGroup,
                );

                // Delete group button (subtle danger tint)
                let del_rc = rect(del_l, r2y + 6.0, del_l + del_w, r2y + 30.0);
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

                // Row 3: Switch trigger + circled 'i' info popover (showing playback sequence / pick-order hint)
                let r3y = r2y + 36.0;
                self.draw_divider(x, r3y, w);

                let group_videos = self
                    .config
                    .active_group_ref()
                    .map(|g| g.videos.clone())
                    .unwrap_or_default();
                let strip_text = if group_videos.is_empty() {
                    s.tip_group_pick_order.to_string()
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
                    format!("{}{}", prefix, parts.join("  →  "))
                };

                let track_l = x + 104.0;
                let track_r = x + w - 10.0;
                self.renderer.draw_text(
                    s.lbl_group_trigger,
                    rect(x + 10.0, r3y, track_l - 22.0, r3y + 34.0),
                    &self.renderer.font_small,
                    p.text_secondary,
                    false,
                    false,
                    true,
                );
                let trigger_info_cx =
                    (x + 10.0 + estimate_text_width_dip(s.lbl_group_trigger) + 11.0)
                        .min(track_l - 12.0);
                self.draw_info_button(trigger_info_cx, r3y + 17.0, &strip_text);

                let triggers = [
                    (s.opt_off, 0u32),
                    (s.opt_on_video_end, PLAYLIST_ON_VIDEO_END),
                    ("5m", 5u32),
                    ("15m", 15u32),
                    ("30m", 30u32),
                    ("60m", 60u32),
                    (s.opt_on_boot, PLAYLIST_ON_BOOT),
                ];
                let track_rc = rect(track_l, r3y + 5.0, track_r, r3y + 29.0);
                self.renderer.fill_round_rect(track_rc, 6.0, p.control_bg);
                self.renderer
                    .stroke_round_rect(track_rc, 6.0, p.control_border, 0.9);
                let inner_w = (track_r - track_l - 4.0).max(140.0);
                let t_cell_w = inner_w / triggers.len() as f32;
                for (i, (tlbl, tval)) in triggers.iter().enumerate() {
                    let tx = track_l + 2.0 + i as f32 * t_cell_w;
                    let brc = rect(tx, track_rc.top + 2.0, tx + t_cell_w, track_rc.bottom - 2.0);
                    let active = self.config.playlist_interval_mins == *tval;
                    let hov = pt_in_rect(self.mouse_x, self.mouse_y, brc);
                    if active {
                        self.renderer.fill_round_rect_gradient(
                            brc,
                            4.5,
                            p.accent_start,
                            p.accent_mid,
                            p.accent_end,
                        );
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
                        if hov {
                            self.renderer.fill_round_rect(brc, 4.5, p.card_hover);
                        }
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
                }
            }

            y += grp_h;
        }
        y += 10.0;

        // Proactive oversize MP4 prompt banner (ONLY shown when a newly loaded MP4 is large enough
        // to risk noticeably higher GPU/RAM overhead and compressing offers a real reduction).
        if let Some(prompt) = self.oversize_prompt.clone() {
            let prc = rect(x, y, x + w, y + 34.0);
            let tint = D2D1_COLOR_F {
                r: p.accent.r,
                g: p.accent.g,
                b: p.accent.b,
                a: if p.dark { 0.14 } else { 0.10 },
            };
            self.renderer.fill_round_rect(prc, 7.0, tint);
            self.renderer.stroke_round_rect(prc, 7.0, p.accent, 0.9);

            let target_tag = if self.config.import_resolution == ImportResolution::Original {
                "2K"
            } else {
                match self.config.import_resolution {
                    ImportResolution::P720 => "720p",
                    ImportResolution::P1080 => "1080p",
                    ImportResolution::P1440 => "2K",
                    ImportResolution::Original => "2K",
                }
            };
            let msg = format!(
                "{} ({}×{} · {:.0}MB) · {} [{}]",
                s.banner_oversize_prefix,
                prompt.info.width,
                prompt.info.height,
                prompt.info.size_mb,
                s.banner_oversize_suffix,
                target_tag,
            );
            self.renderer.draw_text(
                &msg,
                rect(x + 10.0, y, x + w - 134.0, y + 34.0),
                &self.renderer.font_small,
                p.text_primary,
                false,
                false,
                true,
            );
            self.draw_button(
                rect(x + w - 126.0, y + 5.0, x + w - 32.0, y + 29.0),
                if self.optimizing { "..." } else { s.btn_make_compressed },
                true,
                Action::ConfirmCompressPrompt,
            );
            let close_rc = rect(x + w - 26.0, y + 6.0, x + w - 6.0, y + 28.0);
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
                action: Action::DismissCompressPrompt,
            });
            y += 42.0;
        }

        if lib.is_empty() {
            if self.config.ui_layout == UiLayout::List {
                // First-run vertical list-style onboarding card
                let card_h = 204.0;
                let card = rect(x, y, x + w, y + card_h);
                self.renderer.fill_glass(card, 8.0, p.card_bg, p.glass_rim);
                self.renderer
                    .stroke_round_rect(card, 8.0, p.card_border, 1.0);
                self.renderer.draw_text(
                    s.onboard_title,
                    rect(x + 14.0, y + 10.0, x + w - 14.0, y + 32.0),
                    &self.renderer.font_title,
                    p.text_primary,
                    false,
                    false,
                    true,
                );
                self.renderer.draw_text(
                    s.onboard_subtitle,
                    rect(x + 14.0, y + 32.0, x + w - 14.0, y + 52.0),
                    &self.renderer.font_small,
                    p.text_secondary,
                    false,
                    false,
                    true,
                );
                self.draw_divider(x, y + 58.0, w);

                let steps = [
                    (s.onboard_step1_t, s.onboard_step1_d),
                    (s.onboard_step2_t, s.onboard_step2_d),
                    (s.onboard_step3_t, s.onboard_step3_d),
                ];
                let step_h = 32.0;
                for (i, (st, sd)) in steps.iter().enumerate() {
                    let sy = y + 58.0 + i as f32 * step_h;
                    if i > 0 {
                        self.draw_divider(x, sy, w);
                    }
                    self.renderer
                        .fill_circle(x + 18.0, sy + step_h * 0.5, 3.0, p.accent);
                    self.renderer.draw_text(
                        st,
                        rect(x + 28.0, sy, x + w * 0.44, sy + step_h),
                        &self.renderer.font_body_semi,
                        p.text_primary,
                        false,
                        false,
                        true,
                    );
                    self.renderer.draw_text(
                        sd,
                        rect(x + w * 0.44, sy, x + w - 14.0, sy + step_h),
                        &self.renderer.font_small,
                        p.text_secondary,
                        false,
                        true,
                        true,
                    );
                }
                self.draw_divider(x, y + 58.0 + step_h * 3.0, w);

                let cta_w = 186.0;
                self.draw_button(
                    rect(
                        x + (w - cta_w) * 0.5,
                        y + 163.0,
                        x + (w + cta_w) * 0.5,
                        y + 195.0,
                    ),
                    s.btn_pick_first,
                    true,
                    Action::ImportVideo,
                );
                y += card_h + 10.0;
            } else {
                // First-run 3-step card onboarding dropzone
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
            }
        } else {
            if self.config.ui_layout == UiLayout::List {
                y = self.draw_wallpapers_list(x, y, w, &lib, &active_path);
            } else {
                y = self.draw_wallpapers_grid(x, y, w, &lib, &active_path);
            }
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

    fn draw_wallpapers_list(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        lib: &[String],
        active_path: &str,
    ) -> f32 {
        let p = self.palette;
        let s = tr(self.lang);
        const ROW_H: f32 = 58.0;
        const THUMB_W: f32 = 80.0;
        const THUMB_H: f32 = 45.0;

        let list_h = (lib.len() as f32 * ROW_H).max(ROW_H);
        let list_rc = rect(x, y, x + w, y + list_h);
        self.renderer
            .fill_glass(list_rc, 8.0, p.card_bg, p.glass_rim);
        self.renderer
            .stroke_round_rect(list_rc, 8.0, p.card_border, 1.0);

        let (vp_top, vp_bottom) = self.body_bounds;
        let has_active_group =
            !self.config.active_group.is_empty() && self.config.active_group_ref().is_some();

        let drag_active = self
            .drag_wallpaper
            .as_ref()
            .filter(|d| d.active)
            .map(|d| (d.source_idx, d.target_idx));

        for (i, path) in lib.iter().enumerate() {
            let ry = y + i as f32 * ROW_H;
            if ry + ROW_H < vp_top - 4.0 || ry > vp_bottom + 4.0 {
                continue;
            }
            if i > 0 {
                self.draw_divider(x, ry, w);
            }

            let row_rc = rect(x + 3.0, ry + 2.0, x + w - 3.0, ry + ROW_H - 2.0);
            self.library_items.push(LibraryItemGeom {
                index: i,
                path: path.clone(),
                rect: row_rc,
            });
            let is_drag_src = drag_active.is_some_and(|(src, _)| src == i);
            let is_active = !active_path.is_empty() && active_path.eq_ignore_ascii_case(path);
            let group_order = if has_active_group {
                self.config.active_group_video_order(path)
            } else {
                None
            };
            let is_missing = self.missing_paths.contains(path);
            let in_vp = self.mouse_y >= vp_top && self.mouse_y <= vp_bottom;
            let hovered = drag_active.is_none()
                && self.card_menu.is_none()
                && in_vp
                && pt_in_rect(self.mouse_x, self.mouse_y, row_rc);

            if is_drag_src {
                self.renderer.fill_round_rect(
                    row_rc,
                    6.0,
                    rgba(148, 163, 184, if p.dark { 0.14 } else { 0.18 }),
                );
                self.renderer
                    .stroke_round_rect(row_rc, 6.0, p.accent, 1.2);
            } else if is_missing {
                self.renderer.fill_round_rect(
                    row_rc,
                    6.0,
                    rgba(220, 38, 38, if p.dark { 0.13 } else { 0.08 }),
                );
            } else if is_active {
                self.renderer.fill_round_rect(
                    row_rc,
                    6.0,
                    D2D1_COLOR_F {
                        a: if p.dark { 0.14 } else { 0.10 },
                        ..p.accent_start
                    },
                );
                self.renderer.fill_round_rect_gradient(
                    rect(x + 5.0, ry + 11.0, x + 8.0, ry + ROW_H - 11.0),
                    1.5,
                    p.accent_start,
                    p.accent_mid,
                    p.accent_end,
                );
            } else if hovered {
                self.renderer.fill_round_rect(row_rc, 6.0, p.nav_hover);
            }

            let thumb_x = x + 13.0;
            let thumb_y = ry + (ROW_H - THUMB_H) * 0.5;
            let thumb_rc = rect(thumb_x, thumb_y, thumb_x + THUMB_W, thumb_y + THUMB_H);
            if is_missing {
                self.renderer.fill_round_rect(
                    thumb_rc,
                    5.5,
                    rgba(220, 38, 38, if p.dark { 0.22 } else { 0.14 }),
                );
                self.renderer.draw_text(
                    "!",
                    thumb_rc,
                    &self.renderer.font_title,
                    p.danger,
                    true,
                    false,
                    true,
                );
            } else if !self
                .renderer
                .draw_thumbnail_rounded(path, thumb_rc, 5.5, false, false)
            {
                self.renderer.fill_round_rect(thumb_rc, 5.5, p.control_bg);
                self.renderer.draw_text(
                    s.loading_thumb,
                    thumb_rc,
                    &self.renderer.font_caption,
                    p.text_secondary,
                    true,
                    false,
                    true,
                );
            }
            self.renderer.stroke_round_rect(
                thumb_rc,
                5.5,
                if is_missing {
                    p.danger
                } else if is_active {
                    p.accent
                } else if group_order.is_some() {
                    p.mint_border
                } else {
                    p.control_border
                },
                if is_active || group_order.is_some() || is_missing {
                    1.5
                } else {
                    0.8
                },
            );

            self.hits.push(HitRegion {
                rect: row_rc,
                action: if self.editing_group && has_active_group {
                    Action::ToggleVideoInActiveGroup(path.clone())
                } else {
                    Action::ApplyVideo(path.clone())
                },
            });

            let mut right_cursor = x + w - 10.0;
            if is_missing {
                let del_rc = rect(right_cursor - 26.0, ry + 16.0, right_cursor, ry + 42.0);
                let del_hov = self.card_menu.is_none()
                    && in_vp
                    && pt_in_rect(self.mouse_x, self.mouse_y, del_rc);
                self.renderer.fill_round_rect(
                    del_rc,
                    5.5,
                    if del_hov {
                        rgba(220, 38, 38, 0.24)
                    } else {
                        p.control_bg
                    },
                );
                self.renderer.draw_text(
                    "×",
                    del_rc,
                    &self.renderer.font_body_semi,
                    p.danger,
                    true,
                    false,
                    true,
                );
                self.hits.push(HitRegion {
                    rect: del_rc,
                    action: Action::RemoveLibraryVideo(path.clone()),
                });
                right_cursor -= 32.0;
            } else {
                let more_rc = rect(right_cursor - 26.0, ry + 16.0, right_cursor, ry + 42.0);
                let more_hov = self.card_menu.is_none()
                    && in_vp
                    && pt_in_rect(self.mouse_x, self.mouse_y, more_rc);
                if more_hov || hovered {
                    self.renderer.fill_round_rect(
                        more_rc,
                        5.5,
                        if more_hov { p.card_hover } else { p.control_bg },
                    );
                    self.renderer
                        .stroke_round_rect(more_rc, 5.5, p.control_border, 0.8);
                }
                self.renderer.draw_text(
                    "⋯",
                    more_rc,
                    &self.renderer.font_body_semi,
                    if more_hov {
                        p.text_primary
                    } else {
                        p.text_secondary
                    },
                    true,
                    false,
                    true,
                );
                self.hits.push(HitRegion {
                    rect: more_rc,
                    action: Action::OpenCardMenu(path.clone(), more_rc.right, more_rc.bottom + 2.0),
                });
                right_cursor -= 32.0;
            }

            if has_active_group && !is_missing {
                let grp_w = 56.0;
                let grp_rc = rect(right_cursor - grp_w, ry + 18.0, right_cursor, ry + 40.0);
                let grp_hov = self.card_menu.is_none()
                    && in_vp
                    && pt_in_rect(self.mouse_x, self.mouse_y, grp_rc);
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
                    self.hits.push(HitRegion {
                        rect: grp_rc,
                        action: Action::ToggleVideoInActiveGroup(path.clone()),
                    });
                    right_cursor -= grp_w + 6.0;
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
                        self.renderer.fill_round_rect(grp_rc, 5.0, p.control_bg);
                        self.renderer
                            .stroke_round_rect(grp_rc, 5.0, p.control_border, 0.8);
                    }
                    self.renderer.draw_text(
                        s.btn_group_pick,
                        grp_rc,
                        &self.renderer.font_caption,
                        if grp_hov {
                            p.accent_text
                        } else {
                            p.text_primary
                        },
                        true,
                        false,
                        true,
                    );
                    self.hits.push(HitRegion {
                        rect: grp_rc,
                        action: Action::ToggleVideoInActiveGroup(path.clone()),
                    });
                    right_cursor -= grp_w + 6.0;
                }
            }

            if is_active && !is_missing {
                let act_w = (estimate_text_width_dip(s.badge_active) + 14.0).clamp(44.0, 64.0);
                let act_rc = rect(right_cursor - act_w, ry + 18.0, right_cursor, ry + 40.0);
                self.renderer.fill_round_rect_gradient(
                    act_rc,
                    5.0,
                    p.accent_start,
                    p.accent_mid,
                    p.accent_end,
                );
                self.renderer.draw_text(
                    s.badge_active,
                    act_rc,
                    &self.renderer.font_caption,
                    p.accent_text,
                    true,
                    false,
                    true,
                );
                right_cursor -= act_w + 6.0;
            }

            let is_copy =
                !is_missing && crate::player::transcode::is_compressed_copy_path(Path::new(path));
            if is_copy {
                let copy_w = (estimate_text_width_dip(s.badge_copy) + 14.0).clamp(34.0, 54.0);
                let copy_rc = rect(right_cursor - copy_w, ry + 18.0, right_cursor, ry + 40.0);
                self.renderer.fill_round_rect(copy_rc, 5.0, p.mint_soft);
                self.renderer
                    .stroke_round_rect(copy_rc, 5.0, p.accent, 0.85);
                self.renderer.draw_text(
                    s.badge_copy,
                    copy_rc,
                    &self.renderer.font_caption,
                    p.accent,
                    true,
                    false,
                    true,
                );
                right_cursor -= copy_w + 6.0;
            }

            let text_l = thumb_rc.right + 11.0;
            let text_r = (right_cursor - 6.0).max(text_l + 60.0);
            let title = Path::new(path)
                .file_stem()
                .and_then(|n| n.to_str())
                .filter(|n| !n.is_empty())
                .unwrap_or(path);
            self.renderer.draw_text(
                title,
                rect(text_l, ry + 9.0, text_r, ry + 30.0),
                &self.renderer.font_body_semi,
                if is_missing { p.danger } else { p.text_primary },
                false,
                false,
                true,
            );

            let subtitle = if is_missing {
                format!("{}  ·  {}", s.badge_missing, path)
            } else {
                let meta = self.get_copy_hover_meta(path);
                let folder = Path::new(path)
                    .parent()
                    .and_then(|d| d.file_name())
                    .and_then(|n| n.to_str())
                    .unwrap_or("");
                if folder.is_empty() {
                    meta
                } else {
                    format!("{}  ·  {}", meta, folder)
                }
            };
            self.renderer.draw_text(
                &subtitle,
                rect(text_l, ry + 30.0, text_r, ry + 49.0),
                &self.renderer.font_caption,
                p.text_secondary,
                false,
                false,
                true,
            );

            if let Some((src_idx, dst_idx)) = drag_active {
                if dst_idx == i && dst_idx != src_idx {
                    let bar_y = if dst_idx < src_idx {
                        ry - 1.5
                    } else {
                        ry + ROW_H - 1.5
                    };
                    self.renderer.fill_round_rect_gradient(
                        rect(x + 6.0, bar_y, x + w - 6.0, bar_y + 3.0),
                        1.5,
                        p.accent_start,
                        p.accent_mid,
                        p.accent_end,
                    );
                }
            }
        }

        y + list_h + 8.0
    }

    fn draw_wallpapers_grid(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        lib: &[String],
        active_path: &str,
    ) -> f32 {
        let p = self.palette;
        let s = tr(self.lang);
        let cols = if w >= 540.0 { 3 } else { 2 };
        let gap = 10.0;
        let card_w = (w - gap * (cols - 1) as f32) / cols as f32;
        let card_h = (card_w * 9.0 / 16.0).round();

        let (vp_top, vp_bottom) = self.body_bounds;
        let has_active_group =
            !self.config.active_group.is_empty() && self.config.active_group_ref().is_some();

        let drag_active = self
            .drag_wallpaper
            .as_ref()
            .filter(|d| d.active)
            .map(|d| (d.source_idx, d.target_idx));

        for (i, path) in lib.iter().enumerate() {
            let col = i % cols;
            let row = i / cols;
            let cx = x + col as f32 * (card_w + gap);
            let cy = y + row as f32 * (card_h + gap);
            if cy + card_h < vp_top - 4.0 || cy > vp_bottom + 4.0 {
                continue;
            }
            let crc = rect(cx, cy, cx + card_w, cy + card_h);
            self.library_items.push(LibraryItemGeom {
                index: i,
                path: path.clone(),
                rect: crc,
            });
            let is_drag_src = drag_active.is_some_and(|(src, _)| src == i);
            let is_active = !active_path.is_empty() && active_path.eq_ignore_ascii_case(path);
            let group_order = if has_active_group {
                self.config.active_group_video_order(path)
            } else {
                None
            };
            let is_missing = self.missing_paths.contains(path);
            let in_vp = self.mouse_y >= vp_top && self.mouse_y <= vp_bottom;
            let hovered = drag_active.is_none()
                && self.card_menu.is_none()
                && in_vp
                && pt_in_rect(self.mouse_x, self.mouse_y, crc);

            let inner = rect(cx + 1.5, cy + 1.5, cx + card_w - 1.5, cy + card_h - 1.5);
            let mut drew_thumb = false;
            if is_missing {
                self.renderer.fill_round_rect(
                    inner,
                    7.5,
                    rgba(220, 38, 38, if p.dark { 0.14 } else { 0.09 }),
                );
                self.renderer.draw_text(
                    s.badge_missing,
                    rect(
                        inner.left + 8.0,
                        inner.top + 8.0,
                        inner.right - 8.0,
                        inner.bottom - 26.0,
                    ),
                    &self.renderer.font_body_semi,
                    p.danger,
                    true,
                    false,
                    true,
                );
            } else if self
                .renderer
                .draw_thumbnail_rounded(path, inner, 7.5, true, hovered)
            {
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

            if !drew_thumb {
                let scrim = rect(
                    cx + 2.0,
                    cy + card_h - 28.0,
                    cx + card_w - 2.0,
                    cy + card_h - 2.0,
                );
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
                rect(
                    cx + 8.0,
                    cy + card_h - 27.0,
                    cx + card_w - 28.0,
                    cy + card_h - 3.0,
                ),
                &self.renderer.font_small,
                rgba(248, 250, 252, 0.96),
                false,
                false,
                true,
            );

            // Unified top-left badge strip (`y = cy + 7..25`) so Active & Copy pills align cleanly
            // and never collide with or jump away from the top-right Group badge on hover.
            let mut left_badge_x = cx + 7.0;
            let top_badge_limit = if has_active_group {
                cx + card_w - 62.0
            } else {
                cx + card_w - 7.0
            };

            if is_active && !is_missing {
                let act_w = (estimate_text_width_dip(s.badge_active) + 12.0).clamp(40.0, 64.0);
                let badge = rect(left_badge_x, cy + 7.0, (left_badge_x + act_w).min(top_badge_limit), cy + 25.0);
                self.renderer.fill_round_rect_gradient(
                    badge,
                    4.5,
                    p.accent_start,
                    p.accent_mid,
                    p.accent_end,
                );
                self.renderer.draw_text(
                    s.badge_active,
                    badge,
                    &self.renderer.font_caption,
                    p.accent_text,
                    true,
                    false,
                    true,
                );
                left_badge_x = badge.right + 4.0;
            }

            let is_copy =
                !is_missing && crate::player::transcode::is_compressed_copy_path(Path::new(path));
            if is_copy {
                let copy_w = (estimate_text_width_dip(s.badge_copy) + 12.0).clamp(32.0, 48.0);
                let (copy_l, copy_t, copy_r, copy_b) = if left_badge_x + copy_w <= top_badge_limit {
                    (left_badge_x, cy + 7.0, left_badge_x + copy_w, cy + 25.0)
                } else {
                    // Narrow card fallback: wrap neatly onto row 2 on the left instead of colliding.
                    (cx + 7.0, cy + 29.0, cx + 7.0 + copy_w, cy + 47.0)
                };
                let copy_rc = rect(copy_l, copy_t, copy_r, copy_b);
                self.renderer
                    .fill_round_rect(copy_rc, 4.5, rgba(12, 22, 38, 0.84));
                self.renderer
                    .stroke_round_rect(copy_rc, 4.5, p.accent, 0.95);
                self.renderer.draw_text(
                    s.badge_copy,
                    copy_rc,
                    &self.renderer.font_caption,
                    rgba(248, 250, 252, 0.98),
                    true,
                    false,
                    true,
                );

                if hovered {
                    let meta_txt = self.get_copy_hover_meta(path);
                    let tag_w =
                        (estimate_text_width_dip(&meta_txt) + 14.0).clamp(88.0, card_w - 14.0);
                    let tag_y = if copy_t > cy + 20.0 { cy + 51.0 } else { cy + 29.0 };
                    let tag_rc = rect(cx + 7.0, tag_y, (cx + 7.0 + tag_w).min(cx + card_w - 7.0), tag_y + 18.0);
                    self.renderer
                        .fill_round_rect(tag_rc, 4.5, rgba(8, 16, 30, 0.90));
                    self.renderer
                        .stroke_round_rect(tag_rc, 4.5, p.accent, 0.9);
                    self.renderer.draw_text(
                        &meta_txt,
                        tag_rc,
                        &self.renderer.font_caption,
                        rgba(248, 250, 252, 0.98),
                        true,
                        false,
                        true,
                    );
                }
            }

            if is_active && !is_missing {
                let glow_rc = rect(
                    crc.left - 1.5,
                    crc.top - 1.5,
                    crc.right + 1.5,
                    crc.bottom + 1.5,
                );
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

            self.hits.push(HitRegion {
                rect: crc,
                action: if self.editing_group && has_active_group {
                    Action::ToggleVideoInActiveGroup(path.clone())
                } else {
                    Action::ApplyVideo(path.clone())
                },
            });

            if has_active_group && !is_missing {
                let grp_rc = rect(cx + card_w - 57.0, cy + 7.0, cx + card_w - 7.0, cy + 25.0);
                let grp_hov = self.card_menu.is_none()
                    && in_vp
                    && pt_in_rect(self.mouse_x, self.mouse_y, grp_rc);
                if let Some(ord) = group_order {
                    let lbl = format!("✓ #{}", ord);
                    if grp_hov {
                        self.renderer.fill_round_rect_gradient(
                            grp_rc,
                            4.5,
                            p.accent_hover_start,
                            p.accent_hover_mid,
                            p.accent_hover_end,
                        );
                    } else {
                        self.renderer.fill_round_rect_gradient(
                            grp_rc,
                            4.5,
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
                            4.5,
                            p.accent_start,
                            p.accent_mid,
                            p.accent_end,
                        );
                    } else {
                        self.renderer
                            .fill_round_rect(grp_rc, 4.5, rgba(20, 14, 22, 0.78));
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

            if !(self.editing_group && has_active_group) {
                let del_rc = rect(
                    cx + card_w - 24.0,
                    cy + card_h - 24.0,
                    cx + card_w - 6.0,
                    cy + card_h - 6.0,
                );
                let del_hov = self.card_menu.is_none()
                    && in_vp
                    && pt_in_rect(self.mouse_x, self.mouse_y, del_rc);
                if hovered || del_hov {
                    if del_hov {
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

            if is_drag_src {
                self.renderer.fill_round_rect(
                    crc,
                    8.5,
                    rgba(10, 14, 24, if p.dark { 0.58 } else { 0.36 }),
                );
                self.renderer
                    .stroke_round_rect(crc, 8.5, p.accent, 1.5);
            }

            if let Some((src_idx, dst_idx)) = drag_active {
                if dst_idx == i && dst_idx != src_idx {
                    let bar_x = if dst_idx < src_idx {
                        (cx - gap * 0.5 - 2.0).max(x - 2.0)
                    } else {
                        (cx + card_w + gap * 0.5 - 2.0).min(x + w - 2.0)
                    };
                    self.renderer.fill_round_rect_gradient(
                        rect(bar_x, cy + 4.0, bar_x + 4.0, cy + card_h - 4.0),
                        2.0,
                        p.accent_start,
                        p.accent_mid,
                        p.accent_end,
                    );
                }
            }
        }

        let rows = (lib.len() + cols - 1) / cols;
        y + rows as f32 * (card_h + gap) + 4.0
    }

    fn resolve_active_video_dims(&mut self) -> (u32, u32) {
        if let Some(primary) = self.telemetry.as_ref().and_then(|t| t.primary.as_ref()) {
            if primary.video_w >= 2 && primary.video_h >= 2 {
                return (primary.video_w, primary.video_h);
            }
        }
        let path = self.config.video_path.clone();
        if path.is_empty() {
            return (2560, 1080);
        }
        if let Some((ref cached_path, w, h)) = self.active_video_dims {
            if cached_path.eq_ignore_ascii_case(&path) {
                return (w, h);
            }
        }
        let probed = crate::player::transcode::probe_video_dimensions(&path).unwrap_or((2560, 1440));
        self.active_video_dims = Some((path, probed.0.max(2), probed.1.max(2)));
        (probed.0.max(2), probed.1.max(2))
    }

    fn push_cover_offset_live(&mut self, force: bool) {
        let now = std::time::Instant::now();
        let should_push = force
            || self
                .cover_last_push
                .is_none_or(|t| now.duration_since(t) >= std::time::Duration::from_millis(65));
        if should_push {
            self.cover_last_push = Some(now);
            let _ = self.config.save();
            self.send_ipc_async_and_refresh("RELOAD", false);
        }
    }

    fn focus_cover_input(&mut self) {
        self.cover_input_focused = true;
        self.cover_input_buf = self.config.active_cover_offset_x().to_string();
        self.cover_input_replace_on_type = true;
        self.active_info = None;
        self.request_repaint();
    }

    fn commit_cover_input(&mut self) {
        if !self.cover_input_focused {
            return;
        }
        self.cover_input_focused = false;
        self.cover_input_replace_on_type = false;
        let cur = self.config.active_cover_offset_x();
        let next = parse_cover_coord_input(&self.cover_input_buf, cur);
        self.cover_input_buf.clear();
        let active_path = self.config.video_path.clone();
        if !active_path.is_empty() && next != cur {
            self.config.set_cover_offset_for(&active_path, next);
            self.push_cover_offset_live(true);
        } else {
            self.push_cover_offset_live(true);
        }
        self.request_repaint();
    }

    fn cancel_cover_input(&mut self) {
        if self.cover_input_focused {
            self.cover_input_focused = false;
            self.cover_input_replace_on_type = false;
            self.cover_input_buf.clear();
            self.request_repaint();
        }
    }

    fn nudge_cover_offset(&mut self, delta: i32) {
        let active_path = self.config.video_path.clone();
        if active_path.is_empty() {
            return;
        }
        let cur = self.config.active_cover_offset_x() as i32;
        let next = (cur + delta).clamp(0, 100) as u8;
        if next as i32 != cur {
            self.config.set_cover_offset_for(&active_path, next);
            if self.cover_input_focused {
                self.cover_input_buf = next.to_string();
                self.cover_input_replace_on_type = false;
            }
            self.push_cover_offset_live(false);
            self.request_repaint();
        }
    }

    /// Minimalist, elegant Cover framing panel shown inline beneath "Scaling Mode -> Crop to Fill":
    /// Left: clean numeric coordinate input (`X [ 50 ] %`) with optional `↺ 50` center reset.
    /// Right: real-aspect-ratio visual preview of the active wallpaper with darkened cropped wings
    /// and a draggable viewfinder frame illustrating the exact portion shown on the primary monitor.
    fn draw_cover_framing_row(&mut self, x: f32, y: f32, w: f32, row_h: f32) {
        let p = self.palette;
        let s = tr(self.lang);
        let offset_x = self.config.active_cover_offset_x();

        let preview_slot_w = (w * 0.36).clamp(168.0, 218.0);
        let preview_slot_h = (row_h - 16.0).max(62.0);
        let preview_slot_r = x + w - 12.0;
        let preview_slot_l = preview_slot_r - preview_slot_w;
        let preview_slot_t = y + (row_h - preview_slot_h) * 0.5;

        let left_l = x + 12.0;
        let left_r = (preview_slot_l - 14.0).max(left_l + 160.0);

        // Row 1 (left): crisp title + info icon
        let lbl_w = estimate_text_width_dip(s.lbl_cover_pos).min(136.0);
        self.renderer.draw_text(
            s.lbl_cover_pos,
            rect(left_l, y + 9.0, left_l + lbl_w + 4.0, y + 29.0),
            &self.renderer.font_body_semi,
            p.text_primary,
            false,
            false,
            true,
        );
        self.draw_info_button(left_l + lbl_w + 13.0, y + 19.0, s.sub_cover_pos);

        // Row 2 (left): sleek numeric coordinate input (`X  [ 50 ]  %`) + optional `↺ 50` reset pill
        let input_rc = rect(left_l, y + 34.0, left_l + 114.0, y + 60.0);
        let input_hov = self.card_menu.is_none() && pt_in_rect(self.mouse_x, self.mouse_y, input_rc);
        if self.cover_input_focused {
            self.renderer.fill_round_rect(
                rect(
                    input_rc.left - 1.5,
                    input_rc.top - 1.5,
                    input_rc.right + 1.5,
                    input_rc.bottom + 1.5,
                ),
                7.5,
                D2D1_COLOR_F {
                    a: if p.dark { 0.22 } else { 0.16 },
                    ..p.accent
                },
            );
        }
        self.renderer.fill_round_rect(
            input_rc,
            6.5,
            if self.cover_input_focused {
                p.card_bg
            } else if input_hov {
                p.nav_hover
            } else {
                p.control_bg
            },
        );
        self.renderer.stroke_round_rect(
            input_rc,
            6.5,
            if self.cover_input_focused {
                p.accent
            } else if input_hov {
                p.text_secondary
            } else {
                p.control_border
            },
            if self.cover_input_focused { 1.5 } else { 0.9 },
        );

        // Prefix `X`
        self.renderer.draw_text(
            "X",
            rect(input_rc.left + 8.0, input_rc.top, input_rc.left + 24.0, input_rc.bottom),
            &self.renderer.font_caption,
            p.text_secondary,
            true,
            false,
            true,
        );
        // Vertical hairline separator after `X`
        self.renderer.fill_round_rect(
            rect(input_rc.left + 25.0, input_rc.top + 6.0, input_rc.left + 26.0, input_rc.bottom - 6.0),
            0.5,
            p.control_border,
        );

        // Editable coordinate text (`0`..`100`)
        let val_rc = rect(input_rc.left + 28.0, input_rc.top + 2.0, input_rc.right - 26.0, input_rc.bottom - 2.0);
        let display_val = if self.cover_input_focused {
            if self.cover_input_replace_on_type {
                self.cover_input_buf.clone()
            } else {
                format!("{}|", self.cover_input_buf)
            }
        } else {
            offset_x.to_string()
        };
        if self.cover_input_focused && self.cover_input_replace_on_type {
            self.renderer.fill_round_rect(
                rect(val_rc.left + 6.0, val_rc.top + 2.0, val_rc.right - 6.0, val_rc.bottom - 2.0),
                3.5,
                D2D1_COLOR_F {
                    a: if p.dark { 0.30 } else { 0.22 },
                    ..p.accent
                },
            );
        }
        self.renderer.draw_text(
            &display_val,
            val_rc,
            &self.renderer.font_body_semi,
            if self.cover_input_focused { p.accent } else { p.text_primary },
            true,
            false,
            true,
        );

        // Suffix `%`
        self.renderer.draw_text(
            "%",
            rect(input_rc.right - 24.0, input_rc.top, input_rc.right - 6.0, input_rc.bottom),
            &self.renderer.font_caption,
            p.text_secondary,
            true,
            false,
            true,
        );
        self.cover_input_rect = Some(input_rc);

        // Range hint `0–100` or one-click `↺ 50` center reset pill
        if offset_x != 50 {
            let rst_rc = rect(input_rc.right + 8.0, input_rc.top, input_rc.right + 56.0, input_rc.bottom);
            let rst_hov = self.card_menu.is_none() && pt_in_rect(self.mouse_x, self.mouse_y, rst_rc);
            self.renderer.fill_round_rect(
                rst_rc,
                6.0,
                if rst_hov { p.nav_hover } else { p.control_bg },
            );
            self.renderer
                .stroke_round_rect(rst_rc, 6.0, p.control_border, 0.8);
            self.renderer.draw_text(
                "↺ 50",
                rst_rc,
                &self.renderer.font_caption,
                if rst_hov { p.accent } else { p.text_secondary },
                true,
                false,
                true,
            );
            self.hits.push(HitRegion {
                rect: rst_rc,
                action: Action::SetCoverOffsetX(50),
            });
        } else {
            self.renderer.draw_text(
                "0 – 100",
                rect(input_rc.right + 10.0, input_rc.top, left_r, input_rc.bottom),
                &self.renderer.font_caption,
                p.text_secondary,
                false,
                false,
                true,
            );
        }

        // Compute real video vs primary monitor aspect ratios for the visual framing box
        let (vw, vh) = self.resolve_active_video_dims();
        let (mw, mh) = self
            .telemetry
            .as_ref()
            .and_then(|t| t.primary.as_ref())
            .filter(|m| m.width > 1 && m.height > 1)
            .map(|m| (m.width as u32, m.height as u32))
            .or_else(|| {
                crate::desktop::primary_monitor()
                    .map(|m| (m.width().max(2) as u32, m.height().max(2) as u32))
            })
            .unwrap_or((1920, 1080));

        let vid_ar = (vw as f32 / vh as f32).clamp(0.65, 3.2);
        let mon_ar = (mw as f32 / mh as f32).clamp(0.5, 3.6);
        let slot_rc = rect(
            preview_slot_l,
            preview_slot_t,
            preview_slot_r,
            preview_slot_t + preview_slot_h,
        );
        let (vid_rc, crop_rc, has_horiz_crop) =
            compute_cover_preview_rects(slot_rc, vid_ar, mon_ar, offset_x);

        // Row 3 (left): concise resolution / crop status caption
        let hint_text = if has_horiz_crop {
            let crop_pct = ((1.0 - (mon_ar / vid_ar)).max(0.0) * 100.0).round() as u32;
            format!("{}×{} → {}×{}  ·  ±{}%", vw, vh, mw, mh, crop_pct)
        } else {
            s.cover_pos_no_crop_hint.to_string()
        };
        self.renderer.draw_text(
            &hint_text,
            rect(left_l, y + 64.0, left_r, y + row_h - 4.0),
            &self.renderer.font_caption,
            p.text_secondary,
            false,
            false,
            true,
        );

        // Right column: refined visual viewfinder box
        self.renderer
            .fill_round_rect(slot_rc, 6.5, rgba(8, 13, 24, if p.dark { 0.50 } else { 0.08 }));
        self.renderer
            .stroke_round_rect(slot_rc, 6.5, p.control_border, 0.8);

        self.renderer
            .fill_round_rect(vid_rc, 5.0, rgba(16, 24, 40, 0.92));
        if !self.config.video_path.is_empty() {
            let _ = self.renderer.draw_thumbnail_rounded(
                &self.config.video_path,
                vid_rc,
                5.0,
                false,
                false,
            );
        }

        // Darken excluded regions outside the viewfinder box
        let scrim = rgba(4, 8, 18, 0.65);
        if crop_rc.left > vid_rc.left + 0.5 {
            self.renderer.fill_round_rect(
                rect(vid_rc.left, vid_rc.top, crop_rc.left, vid_rc.bottom),
                2.0,
                scrim,
            );
        }
        if crop_rc.right < vid_rc.right - 0.5 {
            self.renderer.fill_round_rect(
                rect(crop_rc.right, vid_rc.top, vid_rc.right, vid_rc.bottom),
                2.0,
                scrim,
            );
        }
        if crop_rc.top > vid_rc.top + 0.5 {
            self.renderer.fill_round_rect(
                rect(vid_rc.left, vid_rc.top, vid_rc.right, crop_rc.top),
                2.0,
                scrim,
            );
        }
        if crop_rc.bottom < vid_rc.bottom - 0.5 {
            self.renderer.fill_round_rect(
                rect(vid_rc.left, crop_rc.bottom, vid_rc.right, vid_rc.bottom),
                2.0,
                scrim,
            );
        }

        self.renderer
            .stroke_round_rect(vid_rc, 5.0, rgba(255, 255, 255, 0.22), 0.9);

        let box_hov = self.dragging_cover_pos
            || (self.card_menu.is_none() && pt_in_rect(self.mouse_x, self.mouse_y, vid_rc));
        self.renderer.stroke_round_rect(
            crop_rc,
            4.0,
            if box_hov { p.accent_hover_start } else { p.accent },
            if box_hov { 2.2 } else { 1.8 },
        );
        self.renderer.stroke_round_rect(
            rect(
                crop_rc.left + 1.5,
                crop_rc.top + 1.5,
                crop_rc.right - 1.5,
                crop_rc.bottom - 1.5,
            ),
            3.0,
            rgba(255, 255, 255, 0.72),
            0.85,
        );

        let brk = 7.0f32.min((crop_rc.right - crop_rc.left) * 0.24);
        let brk_c = rgba(255, 255, 255, 0.94);
        self.renderer.fill_round_rect(
            rect(crop_rc.left + 3.0, crop_rc.top + 3.0, crop_rc.left + 3.0 + brk, crop_rc.top + 4.8),
            0.9,
            brk_c,
        );
        self.renderer.fill_round_rect(
            rect(crop_rc.right - 3.0 - brk, crop_rc.top + 3.0, crop_rc.right - 3.0, crop_rc.top + 4.8),
            0.9,
            brk_c,
        );
        self.renderer.fill_round_rect(
            rect(crop_rc.left + 3.0, crop_rc.bottom - 4.8, crop_rc.left + 3.0 + brk, crop_rc.bottom - 3.0),
            0.9,
            brk_c,
        );
        self.renderer.fill_round_rect(
            rect(crop_rc.right - 3.0 - brk, crop_rc.bottom - 4.8, crop_rc.right - 3.0, crop_rc.bottom - 3.0),
            0.9,
            brk_c,
        );

        let mid_x = (crop_rc.left + crop_rc.right) * 0.5;
        let mid_y = (crop_rc.top + crop_rc.bottom) * 0.5;
        let pill_rc = rect(mid_x - 14.0, mid_y - 8.0, mid_x + 14.0, mid_y + 8.0);
        self.renderer
            .fill_round_rect(pill_rc, 4.0, rgba(8, 16, 30, 0.74));
        self.renderer.draw_text(
            if has_horiz_crop { "↔" } else { "□" },
            pill_rc,
            &self.renderer.font_caption,
            rgba(255, 255, 255, 0.95),
            true,
            false,
            true,
        );

        self.cover_preview = Some(CoverPreviewGeom {
            vid_rect: vid_rc,
            crop_rect: crop_rc,
            has_horiz_crop,
        });
    }

    /// Playback, Color, Pacing, Occlusion, Anti-Flash, Battery, Playlist & App Rules.
    fn draw_playback_page_legacy(&mut self, x: f32, mut y: f32, w: f32) -> f32 {
        let s = tr(self.lang);
        let row_h = 34.0;

        // Section 1: Display, Color & Pacing (4 rows, + inline Cover framing box when Cover is active)
        y = self.draw_section_label(x, y, w, s.sec_playback);
        let show_cover_box = self.config.scale_mode == ScaleMode::Cover;
        let cover_box_h = if show_cover_box { 88.0 } else { 0.0 };
        let grp1_h = row_h * 4.0 + cover_box_h;
        let grp1 = rect(x, y, x + w, y + grp1_h);
        self.renderer.fill_glass(grp1, 8.0, self.palette.card_bg, self.palette.glass_rim);
        self.renderer
            .stroke_round_rect(grp1, 8.0, self.palette.card_border, 1.0);

        let mut ry = y;
        self.draw_inline_segmented(
            x,
            ry,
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
        ry += row_h;
        self.draw_divider(x, ry, w);

        if show_cover_box {
            self.draw_cover_framing_row(x, ry, w, cover_box_h);
            ry += cover_box_h;
            self.draw_divider(x, ry, w);
        }

        self.draw_inline_segmented(
            x,
            ry,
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
        ry += row_h;
        self.draw_divider(x, ry, w);

        self.draw_inline_segmented(
            x,
            ry,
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
        ry += row_h;
        self.draw_divider(x, ry, w);

        self.draw_inline_segmented(
            x,
            ry,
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
        y += grp1_h + 7.0;
        y
    }

    fn draw_power_page_legacy(&mut self, x: f32, mut y: f32, w: f32) -> f32 {
        let s = tr(self.lang);
        let row_h = 34.0;

        // Section 2: Battery & Playlist Group (4 rows)
        y = self.draw_section_label(x, y, w, s.sec_laptop_auto);
        let grp2 = rect(x, y, x + w, y + row_h * 4.0);
        self.renderer.fill_glass(grp2, 8.0, self.palette.card_bg, self.palette.glass_rim);
        self.renderer
            .stroke_round_rect(grp2, 8.0, self.palette.card_border, 1.0);

        self.draw_inline_segmented(
            x,
            y,
            w,
            s.lbl_battery,
            s.sub_battery,
            &[
                (s.opt_bat_pause, BatteryPolicy::Pause),
                ("24", BatteryPolicy::Fps24),
                (s.opt_fps_rec, BatteryPolicy::Fps30),
                ("60", BatteryPolicy::Fps60),
                (s.opt_fps_native, BatteryPolicy::Native),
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
        y += row_h * 4.0 + 7.0;

        // Section 3: Occlusion Hibernate, Anti-Flash & Hotkeys (4 rows)
        y = self.draw_section_label(x, y, w, s.sec_occlusion);
        let grp3 = rect(x, y, x + w, y + row_h * 4.0);
        self.renderer.fill_glass(grp3, 8.0, self.palette.card_bg, self.palette.glass_rim);
        self.renderer
            .stroke_round_rect(grp3, 8.0, self.palette.card_border, 1.0);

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
        let p = self.palette;
        y += row_h * 4.0 + 7.0;

        // Section 4: Zero-INI Graphical Per-App Rules (Blacklist & Whitelist + Running Apps + .exe Picker)
        y = self.draw_section_label(x, y, w, s.sec_app_rules);

        let bl_chips = self.build_app_rule_chips(true);
        let wl_chips = self.build_app_rule_chips(false);
        let bl_h = measure_chip_flow_height(w - 24.0, &bl_chips);
        let wl_h = measure_chip_flow_height(w - 24.0, &wl_chips);
        let block1_h = 30.0 + bl_h + 8.0;
        let block2_h = 30.0 + wl_h + 8.0;
        let grp4_h = block1_h + block2_h;

        let grp4 = rect(x, y, x + w, y + grp4_h);
        self.renderer.fill_glass(grp4, 8.0, p.card_bg, p.glass_rim);
        self.renderer
            .stroke_round_rect(grp4, 8.0, p.card_border, 1.0);

        // Sub-block 1: Force-Hibernate Blacklist (compact header + click-to-open info icon)
        let bl_max_x = x + w - 216.0;
        self.renderer.draw_text(
            s.lbl_blacklist,
            rect(x + 12.0, y + 4.0, bl_max_x - 20.0, y + 28.0),
            &self.renderer.font_body_semi,
            p.text_primary,
            false,
            false,
            true,
        );
        let bl_info_cx = (x + 12.0 + estimate_text_width_dip(s.lbl_blacklist) + 12.0)
            .min(bl_max_x - 8.0);
        self.draw_info_button(bl_info_cx, y + 16.0, s.sub_blacklist);
        self.draw_button(
            rect(x + w - 198.0, y + 5.0, x + w - 110.0, y + 27.0),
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
            rect(x + w - 104.0, y + 5.0, x + w - 12.0, y + 27.0),
            &refresh_lbl,
            false,
            Action::RefreshRunningApps,
        );
        self.draw_chip_flow(x + 12.0, y + 32.0, w - 24.0, &bl_chips);

        // Divider between Blacklist & Whitelist
        let mid_y = y + block1_h;
        self.draw_divider(x, mid_y, w);

        // Sub-block 2: Ignore-Occlusion Whitelist (compact header + click-to-open info icon)
        let wl_max_x = x + w - 116.0;
        self.renderer.draw_text(
            s.lbl_whitelist,
            rect(x + 12.0, mid_y + 4.0, wl_max_x - 20.0, mid_y + 28.0),
            &self.renderer.font_body_semi,
            p.text_primary,
            false,
            false,
            true,
        );
        let wl_info_cx = (x + 12.0 + estimate_text_width_dip(s.lbl_whitelist) + 12.0)
            .min(wl_max_x - 8.0);
        self.draw_info_button(wl_info_cx, mid_y + 16.0, s.sub_whitelist);
        self.draw_button(
            rect(x + w - 100.0, mid_y + 5.0, x + w - 12.0, mid_y + 27.0),
            s.btn_pick_exe,
            false,
            Action::PickWhitelistExe,
        );
        self.draw_chip_flow(x + 12.0, mid_y + 32.0, w - 24.0, &wl_chips);

        y += grp4_h + 7.0;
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

        // Unified list-style live telemetry card (2 paired key-value rows + per-monitor list)
        y = self.draw_section_label(x, y, w, s.sec_telemetry);
        if let Some(tele) = self.telemetry.clone() {
            let kpis = [
                (
                    s.kpi_mem,
                    format!("{:.1} / VRAM {:.0}M", tele.working_set_mb, tele.vram_mb),
                ),
                (s.kpi_gpu, short_gpu_name(&tele.adapter_name)),
                (
                    s.kpi_topo,
                    if tele.topology.contains("24H2") {
                        "24H2+ Raised".to_string()
                    } else {
                        tele.topology.clone()
                    },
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
                ),
            ];

            if self.config.ui_layout == UiLayout::List {
                let kpi_row_h = 30.0;
                let kpi_card_h = kpi_row_h * 2.0;
                let krc = rect(x, y, x + w, y + kpi_card_h);
                self.renderer.fill_glass(krc, 8.0, p.card_bg, p.glass_rim);
                self.renderer
                    .stroke_round_rect(krc, 8.0, p.card_border, 1.0);
                let mid = x + w * 0.5;
                for row in 0..2 {
                    let ry = y + row as f32 * kpi_row_h;
                    if row > 0 {
                        self.draw_divider(x, ry, w);
                    }
                    self.renderer
                        .draw_line(mid, ry + 6.0, mid, ry + kpi_row_h - 6.0, p.divider, 1.0);

                    let (ll, lv) = &kpis[row * 2];
                    self.renderer.draw_text(
                        ll,
                        rect(x + 12.0, ry, x + 98.0, ry + kpi_row_h),
                        &self.renderer.font_small,
                        p.text_secondary,
                        false,
                        false,
                        true,
                    );
                    self.renderer.draw_text(
                        lv,
                        rect(x + 98.0, ry, mid - 12.0, ry + kpi_row_h),
                        &self.renderer.font_body_semi,
                        p.text_primary,
                        false,
                        true,
                        true,
                    );

                    let (rl, rv) = &kpis[row * 2 + 1];
                    self.renderer.draw_text(
                        rl,
                        rect(mid + 12.0, ry, mid + 98.0, ry + kpi_row_h),
                        &self.renderer.font_small,
                        p.text_secondary,
                        false,
                        false,
                        true,
                    );
                    self.renderer.draw_text(
                        rv,
                        rect(mid + 98.0, ry, x + w - 12.0, ry + kpi_row_h),
                        &self.renderer.font_body_semi,
                        p.text_primary,
                        false,
                        true,
                        true,
                    );
                }
                y += kpi_card_h + 7.0;
            } else {
                let gap = 7.0;
                let kw = (w - gap * 3.0) / 4.0;
                let kh = 40.0;
                for (i, (lbl, val)) in kpis.iter().enumerate() {
                    let kx = x + i as f32 * (kw + gap);
                    let krc = rect(kx, y, kx + kw, y + kh);
                    self.renderer.fill_glass(krc, 8.0, p.card_bg, p.glass_rim);
                    self.renderer
                        .stroke_round_rect(krc, 8.0, p.card_border, 1.0);
                    self.renderer.draw_text(
                        lbl,
                        rect(kx + 10.0, y + 4.0, kx + kw - 8.0, y + 17.0),
                        &self.renderer.font_caption,
                        p.text_secondary,
                        false,
                        false,
                        true,
                    );
                    self.renderer.draw_text(
                        val,
                        rect(kx + 10.0, y + 17.0, kx + kw - 8.0, y + 36.0),
                        &self.renderer.font_body_semi,
                        p.text_primary,
                        false,
                        false,
                        true,
                    );
                }
                y += kh + 7.0;
            }

            if let Some(ref m) = tele.primary {
                let mrc = rect(x, y, x + w, y + 40.0);
                self.renderer.fill_glass(mrc, 8.0, p.card_bg, p.glass_rim);
                self.renderer
                    .stroke_round_rect(mrc, 8.0, p.card_border, 1.0);
                self.renderer
                    .fill_circle(x + 13.0, y + 13.0, 3.6, state_color(&p, &m.state));

                let hw = if m.state == "Hibernated" || m.state == "NoVideo" {
                    s.state_sleeping
                } else if m.hw_decode {
                    s.hw_decode_ok
                } else {
                    s.sw_decode_warn
                };
                let l1 = format!(
                    "{}×{}  ·  {}  ·  {}  ·  {}  ·  {:.1} fps",
                    m.width, m.height, m.state, m.render_path, hw, m.fps
                );
                self.renderer.draw_text(
                    &l1,
                    rect(x + 23.0, y + 3.0, x + w - 12.0, y + 21.0),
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
                    rect(x + 23.0, y + 20.0, x + w - 12.0, y + 37.0),
                    &self.renderer.font_caption,
                    p.text_secondary,
                    false,
                    false,
                    true,
                );
                y += 46.0;
            }
        } else {
            let empty = rect(x, y, x + w, y + 38.0);
            self.renderer.fill_glass(empty, 8.0, p.card_bg, p.glass_rim);
            self.renderer
                .stroke_round_rect(empty, 8.0, p.card_border, 1.0);
            self.renderer.draw_text(
                s.daemon_offline_diag,
                rect(x + 12.0, y, x + w - 114.0, y + 38.0),
                &self.renderer.font_small,
                p.text_secondary,
                false,
                false,
                true,
            );
            self.draw_button(
                rect(x + w - 104.0, y + 6.0, x + w - 10.0, y + 32.0),
                s.btn_start_engine,
                true,
                Action::StartDaemon,
            );
            y += 45.0;
        }

        // Language, Theme, Layout, Installation, Autostart & Maintenance card
        y += 2.0;
        y = self.draw_section_label(x, y, w, s.sec_install);
        let row_h = 34.0;
        let card_h = row_h * 3.0 + 30.0 + 34.0 + 38.0; // 204.0
        let card = rect(x, y, x + w, y + card_h);
        self.renderer.fill_glass(card, 8.0, p.card_bg, p.glass_rim);
        self.renderer
            .stroke_round_rect(card, 8.0, p.card_border, 1.0);

        // Row 1: 5-Language Selector (Auto | 中文 | 日本語 | EN | ES | FR)
        self.draw_inline_segmented(
            x,
            y,
            w,
            s.lbl_language,
            "",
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
        self.draw_divider(x, y + row_h, w);

        // Row 2: Visual Theme Style (默认 | 暖色调 | 冷色调)
        self.draw_inline_segmented(
            x,
            y + row_h,
            w,
            s.lbl_ui_theme,
            "",
            &[
                (s.opt_theme_win11, UiThemeStyle::Win11),
                (s.opt_theme_warm, UiThemeStyle::Warm),
                (s.opt_theme_ocean, UiThemeStyle::Ocean),
            ],
            self.config.ui_theme,
            Action::SetUiTheme,
        );
        self.draw_divider(x, y + row_h * 2.0, w);

        // Row 3: UI Layout Style (卡片 | 列表)
        self.draw_inline_segmented(
            x,
            y + row_h * 2.0,
            w,
            s.lbl_ui_layout,
            "",
            &[
                (s.opt_layout_grid, UiLayout::Grid),
                (s.opt_layout_list, UiLayout::List),
            ],
            self.config.ui_layout,
            Action::SetUiLayout,
        );
        self.draw_divider(x, y + row_h * 3.0, w);

        // Row 4: Install Status
        let r2y = y + row_h * 3.0;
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
            .fill_circle(x + 14.0, r2y + 15.0, 3.6, status_dot);
        self.renderer.draw_text(
            &status_text,
            rect(x + 24.0, r2y, x + w - 12.0, r2y + 30.0),
            &self.renderer.font_small,
            p.text_primary,
            false,
            false,
            true,
        );
        self.draw_divider(x, r2y + 30.0, w);

        // Row 4: Autostart toggle + Open folder + GitHub Releases
        let r3y = r2y + 30.0;
        let auto_rc = rect(x + 10.0, r3y + 2.0, x + w - 224.0, r3y + 32.0);
        self.renderer.draw_text(
            s.tog_autostart,
            rect(x + 12.0, r3y, x + w - 282.0, r3y + 34.0),
            &self.renderer.font_small,
            p.text_primary,
            false,
            false,
            true,
        );
        self.draw_toggle_pill(x + w - 274.0, r3y + 7.0, self.config.autostart);
        self.hits.push(HitRegion {
            rect: auto_rc,
            action: Action::ToggleAutostart,
        });

        self.draw_button(
            rect(x + w - 216.0, r3y + 5.0, x + w - 116.0, r3y + 29.0),
            s.btn_open_folder,
            false,
            Action::OpenInstallFolder,
        );
        self.draw_button(
            rect(x + w - 110.0, r3y + 5.0, x + w - 12.0, r3y + 29.0),
            s.btn_check_update,
            false,
            Action::OpenReleases,
        );
        self.draw_divider(x, r3y + 34.0, w);

        // Row 5: 3 compact maintenance action buttons
        let bg = 7.0;
        let bw = (w - 24.0 - bg * 2.0) / 3.0;
        let by1 = r3y + 40.0;
        let by2 = r3y + 66.0;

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
            rect(x + 12.0 + (bw + bg) * 2.0, by1, x + w - 12.0, by2),
            s.btn_trim,
            false,
            Action::TrimVram,
        );

        y += card_h + 8.0;

        // Project Developers credits card
        y = self.draw_section_label(x, y, w, s.sec_credits);
        let dev_h = 38.0;
        let dev_card = rect(x, y, x + w, y + dev_h);
        self.renderer.fill_glass(dev_card, 8.0, p.card_bg, p.glass_rim);
        self.renderer
            .stroke_round_rect(dev_card, 8.0, p.card_border, 1.0);

        let devs = ["fUrUa", "搞哥毛哥首席大技霸"];
        let dev_gap = 8.0;
        let dev_col_w = (w - 24.0 - dev_gap) * 0.5;
        for (i, name) in devs.iter().enumerate() {
            let dx = x + 12.0 + i as f32 * (dev_col_w + dev_gap);
            let pill = rect(dx, y + 6.0, dx + dev_col_w, y + dev_h - 6.0);
            self.renderer.fill_round_rect(pill, 6.0, p.control_bg);
            self.renderer
                .stroke_round_rect(pill, 6.0, p.control_border, 1.0);
            self.renderer.fill_circle(
                dx + 12.0,
                y + dev_h * 0.5,
                3.2,
                if i == 0 { p.accent_start } else { p.accent_end },
            );
            let (btn_lbl, btn_act) = if i == 0 {
                (s.btn_github_star, Action::OpenGithubStar)
            } else {
                (s.btn_share_project, Action::ShareProject)
            };
            let name_w = estimate_text_width_dip(name).max(40.0);
            let btn_w = (estimate_text_width_dip(btn_lbl) + 18.0)
                .clamp(68.0, (dev_col_w - 60.0).max(68.0));
            let btn_x = (dx + 22.0 + name_w + 8.0).min(dx + dev_col_w - btn_w - 6.0);
            let name_right = (btn_x - 6.0).max(dx + 32.0);
            self.renderer.draw_text(
                name,
                rect(dx + 22.0, y + 6.0, name_right, y + dev_h - 6.0),
                &self.renderer.font_body_semi,
                p.text_primary,
                false,
                false,
                true,
            );
            let btn_rc = rect(btn_x, y + 9.0, btn_x + btn_w, y + dev_h - 9.0);
            let hov = !self.star_prompt_open && pt_in_rect(self.mouse_x, self.mouse_y, btn_rc);
            if hov {
                self.renderer.fill_round_rect_gradient(
                    btn_rc,
                    5.0,
                    p.accent_hover_start,
                    p.accent_hover_mid,
                    p.accent_hover_end,
                );
            } else {
                self.renderer.fill_round_rect(btn_rc, 5.0, p.mint_soft);
                self.renderer
                    .stroke_round_rect(btn_rc, 5.0, p.accent, 0.95);
            }
            self.renderer.draw_text(
                btn_lbl,
                btn_rc,
                &self.renderer.font_caption,
                if hov { p.accent_text } else { p.accent },
                true,
                false,
                true,
            );
            self.hits.push(HitRegion {
                rect: btn_rc,
                action: btn_act,
            });
        }

        y + dev_h + 6.0
    }

    fn draw_divider(&self, x: f32, y: f32, w: f32) {
        self.renderer
            .draw_line(x + 12.0, y, x + w - 12.0, y, self.palette.divider, 1.0);
    }

    fn draw_section_label(&self, x: f32, y: f32, w: f32, title: &str) -> f32 {
        let p = self.palette;
        self.renderer.fill_round_rect_gradient(
            rect(x + 2.0, y + 3.0, x + 5.0, y + 14.0),
            1.5,
            p.accent_start,
            p.accent_mid,
            p.accent_end,
        );
        self.renderer.draw_text(
            title,
            rect(x + 10.0, y, x + w, y + 17.0),
            &self.renderer.font_heading,
            p.text_primary,
            false,
            false,
            true,
        );
        y + 20.0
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
        let label_col_w = (w * 0.24).clamp(132.0, 154.0);
        let seg_area_w = (w - label_col_w - 24.0).max(240.0);
        let left_max = x + 12.0 + label_col_w;
        let has_info = !sub.is_empty();
        let title_right = if has_info { left_max - 20.0 } else { left_max };

        self.renderer.draw_text(
            title,
            rect(x + 12.0, y, title_right, y + 34.0),
            &self.renderer.font_body_semi,
            p.text_primary,
            false,
            false,
            true,
        );
        if has_info {
            let info_cx = (x + 12.0 + estimate_text_width_dip(title) + 12.0).min(left_max - 8.0);
            self.draw_info_button(info_cx, y + 17.0, sub);
        }

        let gap = 4.0;
        let n = options.len().max(1);
        let bw = (seg_area_w - gap * (n - 1) as f32) / n as f32;
        let start_x = x + w - 12.0 - seg_area_w;

        for (i, (lbl, val)) in options.iter().enumerate() {
            let bx = start_x + i as f32 * (bw + gap);
            let brc = rect(bx, y + 5.0, bx + bw, y + 29.0);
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

    /// Circular `i` info badge right next to a setting title; clicking toggles the floating info popover.
    pub(super) fn draw_info_button(&mut self, cx: f32, cy: f32, info_text: &str) {
        if info_text.is_empty() {
            return;
        }
        let p = self.palette;
        let r = 6.5;
        let hit_rc = rect(cx - 10.0, cy - 10.0, cx + 10.0, cy + 10.0);
        let active = self
            .active_info
            .as_ref()
            .is_some_and(|(txt, _, _)| txt == info_text);
        let hov = pt_in_rect(self.mouse_x, self.mouse_y, hit_rc);

        if active {
            self.renderer.fill_circle(cx, cy, r, p.accent);
        } else if hov {
            self.renderer.fill_circle(cx, cy, r, p.mint_soft);
            self.renderer.stroke_circle(cx, cy, r, p.accent, 1.0);
        } else {
            self.renderer
                .stroke_circle(cx, cy, r, p.text_secondary, 0.95);
        }

        self.renderer.draw_text(
            "i",
            rect(cx - r, cy - r - 0.5, cx + r, cy + r),
            &self.renderer.font_caption,
            if active {
                p.accent_text
            } else if hov {
                p.accent
            } else {
                p.text_secondary
            },
            true,
            false,
            true,
        );
        self.hits.push(HitRegion {
            rect: hit_rc,
            action: Action::ToggleInfo(info_text.to_string(), cx, cy),
        });
    }

    /// Floating frosted popover anchored to the clicked `i` icon, rendered above all scrolled content.
    fn draw_info_popover(&self, w: f32, h: f32) {
        let Some((ref text, ax, ay)) = self.active_info else {
            return;
        };
        let p = self.palette;
        let pop_w = (estimate_text_width_dip(text) + 28.0).clamp(180.0, (w - 28.0).min(360.0));
        let est_lines = ((estimate_text_width_dip(text) / (pop_w - 24.0)).ceil() as usize).clamp(1, 4);
        let pop_h = 18.0 + est_lines as f32 * 17.5;

        let left = (ax - 18.0).clamp(12.0, (w - pop_w - 12.0).max(12.0));
        let mut top = ay + 13.0;
        if top + pop_h > h - H_STATUS - 8.0 {
            top = (ay - pop_h - 13.0).max(8.0);
        }
        let pop_rc = rect(left, top, left + pop_w, top + pop_h);

        let shadow_rc = rect(left, top + 2.0, left + pop_w, top + pop_h + 4.0);
        self.renderer.fill_round_rect(
            shadow_rc,
            8.0,
            rgba(0, 0, 0, if p.dark { 0.36 } else { 0.14 }),
        );
        let bg = popover_bg_color(&p);
        self.renderer.fill_round_rect(pop_rc, 8.0, bg);
        self.renderer
            .stroke_round_rect(pop_rc, 8.0, p.accent, 1.1);
        self.renderer.draw_text(
            text,
            rect(left + 11.0, top + 7.0, left + pop_w - 11.0, top + pop_h - 7.0),
            &self.renderer.font_tooltip,
            p.text_primary,
            false,
            false,
            true,
        );
    }

    /// Floating glassmorphic card context menu styled identically to TinyFlow's current theme
    /// (Warm / Cool / Win11 Default, Light & Dark), rendered at top z-order above all cards.
    fn draw_card_context_menu(&mut self, w: f32, h: f32) {
        let Some(menu) = self.card_menu.clone() else {
            return;
        };
        let p = self.palette;
        let s = tr(self.lang);

        const PAD_X: f32 = 5.0;
        const PAD_Y: f32 = 5.0;
        const ROW_H: f32 = 28.0;
        const SEP_H: f32 = 9.0;

        let mut max_label_w = 0.0f32;
        let mut total_h = PAD_Y * 2.0;
        for item in &menu.items {
            if item.label.is_empty() {
                total_h += SEP_H;
            } else {
                total_h += ROW_H;
                let text = if item.cmd == Some(CardMenuCmd::DeleteFile) && menu.confirm_delete {
                    s.ctx_confirm_delete_file
                } else {
                    item.label.as_str()
                };
                max_label_w = max_label_w.max(estimate_text_width_dip(text));
            }
        }
        let menu_w = (max_label_w + 30.0).clamp(168.0, (w - 20.0).min(278.0));
        let menu_rc = compute_card_menu_rect(menu.anchor_x, menu.anchor_y, menu_w, total_h, w, h);

        if let Some(m) = self.card_menu.as_mut() {
            m.rect = menu_rc;
        }

        // Layered soft ambient drop shadow + glassmorphic themed card shell
        let shadow_outer = rect(
            menu_rc.left - 2.0,
            menu_rc.top + 3.0,
            menu_rc.right + 2.0,
            menu_rc.bottom + 7.0,
        );
        let shadow_inner = rect(
            menu_rc.left,
            menu_rc.top + 1.5,
            menu_rc.right,
            menu_rc.bottom + 3.5,
        );
        self.renderer.fill_round_rect(
            shadow_outer,
            10.0,
            rgba(0, 0, 0, if p.dark { 0.30 } else { 0.10 }),
        );
        self.renderer.fill_round_rect(
            shadow_inner,
            9.0,
            rgba(0, 0, 0, if p.dark { 0.32 } else { 0.12 }),
        );
        self.renderer
            .fill_glass(menu_rc, 8.5, popover_bg_color(&p), p.glass_rim);
        self.renderer.stroke_round_rect(
            menu_rc,
            8.5,
            D2D1_COLOR_F {
                a: if p.dark { 0.36 } else { 0.28 },
                ..p.accent_start
            },
            1.0,
        );

        let mut cy = menu_rc.top + PAD_Y;
        for item in &menu.items {
            if item.label.is_empty() {
                let ly = cy + SEP_H * 0.5;
                self.renderer.draw_line(
                    menu_rc.left + 10.0,
                    ly,
                    menu_rc.right - 10.0,
                    ly,
                    p.divider,
                    1.0,
                );
                cy += SEP_H;
                continue;
            }

            let row_rc = rect(
                menu_rc.left + PAD_X,
                cy + 1.0,
                menu_rc.right - PAD_X,
                cy + ROW_H - 1.0,
            );
            let is_confirm_del = item.cmd == Some(CardMenuCmd::DeleteFile) && menu.confirm_delete;
            let hov = !item.disabled && pt_in_rect(self.mouse_x, self.mouse_y, row_rc);

            let text_color = if item.disabled {
                D2D1_COLOR_F {
                    a: 0.46,
                    ..p.text_secondary
                }
            } else if is_confirm_del {
                self.renderer.fill_round_rect(
                    row_rc,
                    6.0,
                    rgba(220, 38, 38, if hov { 0.96 } else { 0.88 }),
                );
                rgba(255, 255, 255, 1.0)
            } else if item.danger {
                if hov {
                    self.renderer.fill_round_rect(
                        row_rc,
                        6.0,
                        rgba(220, 38, 38, if p.dark { 0.24 } else { 0.13 }),
                    );
                    self.renderer
                        .stroke_round_rect(row_rc, 6.0, rgba(220, 38, 38, 0.45), 0.9);
                }
                p.danger
            } else if hov {
                self.renderer.fill_round_rect_gradient(
                    row_rc,
                    6.0,
                    p.accent_start,
                    p.accent_mid,
                    p.accent_end,
                );
                p.accent_text
            } else {
                p.text_primary
            };

            let display_label = if is_confirm_del {
                s.ctx_confirm_delete_file
            } else {
                item.label.as_str()
            };
            self.renderer.draw_text(
                display_label,
                rect(row_rc.left + 9.0, row_rc.top, row_rc.right - 9.0, row_rc.bottom),
                if is_confirm_del || (hov && !item.danger) {
                    &self.renderer.font_caption
                } else {
                    &self.renderer.font_small
                },
                text_color,
                false,
                false,
                true,
            );

            if !item.disabled {
                if let Some(cmd) = item.cmd {
                    self.hits.push(HitRegion {
                        rect: row_rc,
                        action: Action::CardMenuExec(cmd),
                    });
                }
            }
            cy += ROW_H;
        }
    }

    /// Gentle, respectful open-source GitHub Star prompt modal shown once the user has
    /// accumulated >= 1 hour of active usage and opens the Settings window.
    fn draw_star_prompt_modal(&mut self, w: f32, h: f32) {
        if !self.star_prompt_open {
            self.star_modal_rect = None;
            return;
        }
        let p = self.palette;
        let s = tr(self.lang);

        // Translucent backdrop scrim
        self.renderer.fill_round_rect(
            rect(0.0, 0.0, w, h),
            0.0,
            rgba(0, 0, 0, if p.dark { 0.56 } else { 0.34 }),
        );

        let mrc = compute_star_modal_rect(w, h);
        self.star_modal_rect = Some(mrc);
        let left = mrc.left;
        let top = mrc.top;
        let mw = mrc.right - mrc.left;

        // Elevated drop shadow + high-contrast themed surface
        self.renderer.fill_round_rect(
            rect(left, top + 4.0, mrc.right, mrc.bottom + 8.0),
            12.0,
            rgba(0, 0, 0, if p.dark { 0.50 } else { 0.22 }),
        );
        self.renderer
            .fill_round_rect(mrc, 12.0, popover_bg_color(&p));
        self.renderer
            .stroke_round_rect(mrc, 12.0, p.accent, 1.25);

        // Top 3-stop gradient accent shimmer bar
        self.renderer.fill_round_rect_gradient(
            rect(left + 16.0, top, mrc.right - 16.0, top + 3.0),
            1.5,
            p.accent_start,
            p.accent_mid,
            p.accent_end,
        );

        // Header row: star emblem circle + open-source badge pill + close '×'
        let cx = left + 31.0;
        let cy = top + 28.0;
        self.renderer.fill_circle(cx, cy, 13.0, p.mint_soft);
        self.renderer.stroke_circle(cx, cy, 13.0, p.accent, 1.0);
        self.renderer.draw_text(
            "★",
            rect(cx - 13.0, cy - 13.0, cx + 13.0, cy + 13.0),
            &self.renderer.font_heading,
            p.accent,
            true,
            false,
            true,
        );

        let close_rc = rect(mrc.right - 34.0, top + 14.0, mrc.right - 12.0, top + 36.0);
        let close_hov = pt_in_rect(self.mouse_x, self.mouse_y, close_rc);
        if close_hov {
            self.renderer
                .fill_round_rect(close_rc, 6.0, p.control_bg);
        }
        self.renderer.draw_text(
            "×",
            close_rc,
            &self.renderer.font_heading,
            if close_hov {
                p.text_primary
            } else {
                p.text_secondary
            },
            true,
            false,
            true,
        );
        self.hits.push(HitRegion {
            rect: close_rc,
            action: Action::StarPromptLater,
        });

        let badge_max_w = (close_rc.left - (left + 52.0) - 8.0).max(100.0);
        let badge_w = (estimate_text_width_dip(s.star_modal_badge) + 18.0).min(badge_max_w);
        let badge_rc = rect(left + 52.0, top + 17.0, left + 52.0 + badge_w, top + 39.0);
        self.renderer.fill_round_rect(badge_rc, 11.0, p.control_bg);
        self.renderer
            .stroke_round_rect(badge_rc, 11.0, p.control_border, 0.9);
        self.renderer.draw_text(
            s.star_modal_badge,
            badge_rc,
            &self.renderer.font_caption,
            p.text_secondary,
            true,
            false,
            true,
        );

        // Title & respectful open-source body copy
        self.renderer.draw_text(
            s.star_modal_title,
            rect(left + 18.0, top + 48.0, mrc.right - 18.0, top + 72.0),
            &self.renderer.font_heading,
            p.text_primary,
            false,
            false,
            true,
        );
        self.renderer.draw_text(
            s.star_modal_body,
            rect(left + 18.0, top + 75.0, mrc.right - 18.0, top + 139.0),
            &self.renderer.font_tooltip,
            p.text_secondary,
            false,
            false,
            false,
        );

        // Subtle clickable GitHub repository URL pill
        let repo_rc = rect(left + 18.0, top + 142.0, mrc.right - 18.0, top + 164.0);
        let repo_hov = pt_in_rect(self.mouse_x, self.mouse_y, repo_rc);
        self.renderer.fill_round_rect(
            repo_rc,
            6.0,
            if repo_hov { p.mint_soft } else { p.control_bg },
        );
        self.renderer.stroke_round_rect(
            repo_rc,
            6.0,
            if repo_hov { p.accent } else { p.control_border },
            0.9,
        );
        self.renderer.draw_text(
            "github.com/DickProMax/tinyflow",
            repo_rc,
            &self.renderer.font_caption,
            p.accent,
            true,
            false,
            true,
        );
        self.hits.push(HitRegion {
            rect: repo_rc,
            action: Action::StarPromptAccept,
        });

        // Primary gradient CTA: "★ 前往 GitHub 点 Star"
        let cta_rc = rect(left + 18.0, top + 174.0, mrc.right - 18.0, top + 206.0);
        let cta_hov = pt_in_rect(self.mouse_x, self.mouse_y, cta_rc);
        if cta_hov {
            self.renderer.fill_round_rect_gradient(
                cta_rc,
                7.0,
                p.accent_hover_start,
                p.accent_hover_mid,
                p.accent_hover_end,
            );
        } else {
            self.renderer.fill_round_rect_gradient(
                cta_rc,
                7.0,
                p.accent_start,
                p.accent_mid,
                p.accent_end,
            );
        }
        self.renderer.draw_text(
            s.star_btn_go,
            cta_rc,
            &self.renderer.font_body_semi,
            p.accent_text,
            true,
            false,
            true,
        );
        self.hits.push(HitRegion {
            rect: cta_rc,
            action: Action::StarPromptAccept,
        });

        // Secondary quiet buttons: "稍后再说" | "不再提示"
        let sec_gap = 8.0;
        let sec_w = (mw - 36.0 - sec_gap) * 0.5;
        let sec_y1 = top + 212.0;
        let sec_y2 = top + 238.0;

        let later_rc = rect(left + 18.0, sec_y1, left + 18.0 + sec_w, sec_y2);
        let later_hov = pt_in_rect(self.mouse_x, self.mouse_y, later_rc);
        self.renderer.fill_round_rect(
            later_rc,
            6.0,
            if later_hov { p.card_hover } else { p.control_bg },
        );
        self.renderer
            .stroke_round_rect(later_rc, 6.0, p.control_border, 0.95);
        self.renderer.draw_text(
            s.star_btn_later,
            later_rc,
            &self.renderer.font_small,
            p.text_primary,
            true,
            false,
            true,
        );
        self.hits.push(HitRegion {
            rect: later_rc,
            action: Action::StarPromptLater,
        });

        let never_rc = rect(
            left + 18.0 + sec_w + sec_gap,
            sec_y1,
            mrc.right - 18.0,
            sec_y2,
        );
        let never_hov = pt_in_rect(self.mouse_x, self.mouse_y, never_rc);
        self.renderer.fill_round_rect(
            never_rc,
            6.0,
            if never_hov { p.card_hover } else { p.control_bg },
        );
        self.renderer
            .stroke_round_rect(never_rc, 6.0, p.control_border, 0.95);
        self.renderer.draw_text(
            s.star_btn_never,
            never_rc,
            &self.renderer.font_small,
            p.text_secondary,
            true,
            false,
            true,
        );
        self.hits.push(HitRegion {
            rect: never_rc,
            action: Action::StarPromptDismiss,
        });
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
            .draw_line(mid, y + 6.0, mid, y + 28.0, p.divider, 1.0);

        let lrc = rect(x + 4.0, y + 2.0, mid - 4.0, y + 32.0);
        if pt_in_rect(self.mouse_x, self.mouse_y, lrc) {
            self.renderer.fill_round_rect(lrc, 6.0, p.nav_hover);
        }
        self.renderer.draw_text(
            left.0,
            rect(x + 12.0, y, mid - 56.0, y + 34.0),
            &self.renderer.font_small,
            p.text_primary,
            false,
            false,
            true,
        );
        self.draw_toggle_pill(mid - 50.0, y + 7.0, left.1);
        self.hits.push(HitRegion {
            rect: lrc,
            action: left.2,
        });

        let rrc = rect(mid + 4.0, y + 2.0, x + w - 4.0, y + 32.0);
        if pt_in_rect(self.mouse_x, self.mouse_y, rrc) {
            self.renderer.fill_round_rect(rrc, 6.0, p.nav_hover);
        }
        self.renderer.draw_text(
            right.0,
            rect(mid + 12.0, y, x + w - 56.0, y + 34.0),
            &self.renderer.font_small,
            p.text_primary,
            false,
            false,
            true,
        );
        self.draw_toggle_pill(x + w - 50.0, y + 7.0, right.1);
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
        let top = h - H_STATUS;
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

        let right_text = if let Some(ref t) = self.telemetry {
            format!("RAM {:.0}M · VRAM {:.0}M", t.working_set_mb, t.vram_mb)
        } else {
            String::new()
        };
        let right_w = if right_text.is_empty() {
            0.0
        } else {
            estimate_text_width_dip(&right_text) + 24.0
        };
        let left_max = (w - right_w - 16.0).max(160.0);

        if let Some(ref toast) = self.toast {
            self.renderer.fill_circle(
                17.0,
                top + H_STATUS * 0.5,
                3.6,
                p.mint_text,
            );
            self.renderer.draw_text(
                toast,
                rect(28.0, top, left_max, h),
                &self.renderer.font_small,
                p.mint_text,
                false,
                false,
                true,
            );
        } else {
            let (dot_color, left_text) = if let Some(ref t) = self.telemetry {
                let (st, path, fps) = t
                    .primary
                    .as_ref()
                    .map(|m| (m.state.as_str(), m.render_path.as_str(), m.fps))
                    .unwrap_or(("Idle", "Idle", 0.0));
                (
                    state_color(&p, st),
                    format!("{} · {} · {} · {:.0}fps", st, short_gpu_name(&t.adapter_name), path, fps),
                )
            } else {
                (p.text_secondary, s.status_offline_bar.to_string())
            };
            self.renderer.fill_circle(
                17.0,
                top + H_STATUS * 0.5,
                6.0,
                D2D1_COLOR_F { a: 0.24, ..dot_color },
            );
            self.renderer
                .fill_circle(17.0, top + H_STATUS * 0.5, 3.5, dot_color);
            self.renderer.draw_text(
                &left_text,
                rect(28.0, top, left_max, h),
                &self.renderer.font_small,
                p.text_secondary,
                false,
                false,
                true,
            );
        }

        if !right_text.is_empty() {
            self.renderer.draw_text(
                &right_text,
                rect(left_max + 8.0, top, w - SP_4, h),
                &self.renderer.font_small,
                p.text_secondary,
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

pub(super) fn estimate_text_width_dip(s: &str) -> f32 {
    let mut w = 0.0f32;
    for ch in s.chars() {
        if ch.is_ascii() {
            w += 6.6;
        } else {
            w += 12.6;
        }
    }
    w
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

pub(super) fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

pub(super) fn pt_in_rect(x: f32, y: f32, r: D2D_RECT_F) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

/// Computes an opaque, WCAG-AA-legible popover background for any theme & light/dark mode.
/// Fixes Win11 Dark Mode where `card_bg` is a translucent white tint (`rgba(255,255,255,0.055)`).
pub(crate) fn popover_bg_color(p: &ThemePalette) -> D2D1_COLOR_F {
    let is_light_tint = p.card_bg.r > 0.5 && p.card_bg.g > 0.5 && p.card_bg.b > 0.5;
    if p.dark && is_light_tint {
        rgba(32, 32, 38, 0.97)
    } else {
        D2D1_COLOR_F {
            a: if p.dark { 0.96 } else { 0.98 },
            ..p.card_bg
        }
    }
}

pub(super) fn compute_nav_width(win_w: f32) -> f32 {
    if win_w < NAV_COLLAPSE_BELOW {
        NAV_W_COMPACT
    } else {
        NAV_W
    }
}

pub(super) fn compute_content_area(win_w: f32, nav_w: f32) -> (f32, f32) {
    let avail = (win_w - nav_w - PAGE_PAD_X * 2.0).max(260.0);
    let content_w = avail.min(CONTENT_MAX_W);
    let content_x = nav_w + PAGE_PAD_X + ((avail - content_w) * 0.5).max(0.0);
    (content_x, content_w)
}

/// Clips scrolled-body hit regions (`start_idx..`) strictly to `[vp_left, vp_top]..[vp_right, vp_bottom]`
/// and removes any region scrolled completely outside the viewport so hidden controls cannot hijack
/// left nav rail or bottom status bar clicks.
fn clip_hit_regions_to_viewport(
    hits: &mut Vec<HitRegion>,
    start_idx: usize,
    vp_left: f32,
    vp_top: f32,
    vp_right: f32,
    vp_bottom: f32,
) {
    let mut i = start_idx;
    while i < hits.len() {
        let r = &mut hits[i].rect;
        r.left = r.left.max(vp_left);
        r.right = r.right.min(vp_right);
        r.top = r.top.max(vp_top);
        r.bottom = r.bottom.min(vp_bottom);
        if r.right <= r.left || r.bottom <= r.top {
            hits.remove(i);
        } else {
            i += 1;
        }
    }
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
    }
}

/// Computes the clamped DIP bounding box for the floating card context menu so it always stays
/// fully inside the window viewport between the header and status bar.
fn compute_card_menu_rect(
    anchor_x: f32,
    anchor_y: f32,
    menu_w: f32,
    menu_h: f32,
    win_w: f32,
    win_h: f32,
) -> D2D_RECT_F {
    let min_x = 8.0;
    let max_x = (win_w - menu_w - 8.0).max(min_x);
    let left = if anchor_x + menu_w <= win_w - 8.0 {
        anchor_x.clamp(min_x, max_x)
    } else {
        (anchor_x - menu_w).clamp(min_x, max_x)
    };

    let min_y = 8.0;
    let max_y = (win_h - H_STATUS - menu_h - 6.0).max(min_y);
    let top = if anchor_y + menu_h <= win_h - H_STATUS - 6.0 {
        anchor_y.clamp(min_y, max_y)
    } else {
        (anchor_y - menu_h).clamp(min_y, max_y)
    };
    rect(left, top, left + menu_w, top + menu_h)
}

/// Computes the centered DIP bounding box for the open-source GitHub Star prompt modal,
/// clamped cleanly inside small or high-DPI viewports.
fn compute_star_modal_rect(win_w: f32, win_h: f32) -> D2D_RECT_F {
    let mw = (win_w - 32.0).clamp(280.0, 404.0);
    let mh = 250.0_f32.min((win_h - 28.0).max(210.0));
    let left = ((win_w - mw) * 0.5).max(12.0).round();
    let top = ((win_h - mh) * 0.5).max(12.0).round();
    rect(left, top, left + mw, top + mh)
}

/// Safely moves a local wallpaper file into the Windows Recycle Bin (`FOF_ALLOWUNDO`) without
/// showing system dialogs. Must run on a background worker thread, never on the UI thread.
fn move_file_to_recycle_bin(path: &str) -> Result<(), String> {
    if !Path::new(path).exists() {
        return Ok(());
    }
    let mut wide: Vec<u16> = path.encode_utf16().collect();
    wide.push(0);
    wide.push(0); // SHFileOperationW requires a double-null-terminated path list

    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let mut op = SHFILEOPSTRUCTW {
            wFunc: FO_DELETE,
            pFrom: PCWSTR(wide.as_ptr()),
            fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT).0 as u16,
            ..Default::default()
        };
        let rc = SHFileOperationW(&mut op);
        let aborted = op.fAnyOperationsAborted.as_bool();
        if com_ok {
            CoUninitialize();
        }
        if rc == 0 && !aborted && !Path::new(path).exists() {
            Ok(())
        } else {
            Err(format!("SHFileOperationW failed (code={})", rc))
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
                    app.request_repaint();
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
                app.request_repaint();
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
                app.request_repaint();
                true
            }
            WM_SETTINGCHANGE => {
                app.palette = ThemePalette::from_system_with_style(app.config.ui_theme);
                apply_win11_mica(hwnd, app.palette.dark);
                app.request_repaint();
                true
            }
            WM_SETCURSOR => {
                if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                    let over_cover_input = app
                        .cover_input_rect
                        .is_some_and(|rc| pt_in_rect(app.mouse_x, app.mouse_y, rc));
                    let over_cover_box = app
                        .cover_preview
                        .is_some_and(|cp| pt_in_rect(app.mouse_x, app.mouse_y, cp.vid_rect));
                    let cursor_id = if over_cover_input {
                        IDC_IBEAM
                    } else if app.last_hover_idx.is_some()
                        || app.scrollbar_hovered
                        || app.dragging_scrollbar
                        || app.drag_wallpaper.is_some()
                        || app.dragging_cover_pos
                        || over_cover_box
                    {
                        IDC_HAND
                    } else {
                        IDC_ARROW
                    };
                    if let Ok(cur) = LoadCursorW(None, cursor_id) {
                        SetCursor(cur);
                    }
                    true
                } else {
                    false
                }
            }
            WM_MOUSEMOVE => {
                if !app.tracking_mouse_leave {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    if TrackMouseEvent(&mut tme).is_ok() {
                        app.tracking_mouse_leave = true;
                    }
                }
                let px = (lparam.0 & 0xFFFF) as i16 as f32;
                let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                let scale = 96.0 / app.renderer.dpi;
                app.mouse_x = px * scale;
                app.mouse_y = py * scale;

                if app.dragging_scrollbar {
                    if let Some(sb) = app.scrollbar {
                        let track_h = sb.track_rect.bottom - sb.track_rect.top;
                        let new_scroll = compute_scroll_from_drag(
                            app.mouse_y,
                            sb.track_rect.top,
                            track_h,
                            sb.thumb_h,
                            app.drag_grab_offset,
                            app.max_scroll,
                        );
                        if (new_scroll - app.scroll_y).abs() > 0.25 {
                            app.scroll_y = new_scroll;
                            app.active_info = None;
                            app.request_repaint();
                        }
                    }
                    return (true, None);
                }

                if app.dragging_cover_pos {
                    if let Some(cp) = app.cover_preview {
                        let active_path = app.config.video_path.clone();
                        if !active_path.is_empty() {
                            let new_off = compute_cover_offset_from_drag(
                                app.mouse_x,
                                cp.vid_rect,
                                cp.crop_rect,
                                app.cover_drag_grab_x,
                                cp.has_horiz_crop,
                            );
                            if new_off != app.config.active_cover_offset_x() {
                                app.config.set_cover_offset_for(&active_path, new_off);
                                app.push_cover_offset_live(false);
                                app.request_repaint();
                            }
                        }
                    }
                    return (true, None);
                }

                if let Some(ref mut drag) = app.drag_wallpaper {
                    let dx = app.mouse_x - drag.start_x;
                    let dy = app.mouse_y - drag.start_y;
                    if !drag.active && (dx * dx + dy * dy) >= 36.0 {
                        drag.active = true;
                        app.active_info = None;
                    }
                    if drag.active {
                        let (vp_top, vp_bottom) = app.body_bounds;
                        if app.max_scroll > 0.0 {
                            if app.mouse_y < vp_top + 28.0 {
                                app.scroll_y = (app.scroll_y - 16.0).max(0.0);
                            } else if app.mouse_y > vp_bottom - 28.0 {
                                app.scroll_y = (app.scroll_y + 16.0).min(app.max_scroll);
                            }
                        }
                        drag.target_idx = compute_drag_target_index(
                            &app.library_items,
                            app.mouse_x,
                            app.mouse_y,
                            drag.source_idx,
                        );
                        app.request_repaint();
                    }
                    return (true, None);
                }

                let mut info_dismissed = false;
                if let Some((_, cx, cy)) = app.active_info {
                    // Matches the ±10 DIP click hitbox with a small comfort margin.
                    if (app.mouse_x - cx).abs() > 11.5 || (app.mouse_y - cy).abs() > 11.5 {
                        app.active_info = None;
                        info_dismissed = true;
                    }
                }
                let star_open = app.star_prompt_open;
                let menu_open = app.card_menu.is_some();
                let sb_hov = !star_open
                    && !menu_open
                    && app
                        .scrollbar
                        .is_some_and(|sb| pt_in_rect(app.mouse_x, app.mouse_y, sb.track_rect));
                let sb_changed = sb_hov != app.scrollbar_hovered;
                app.scrollbar_hovered = sb_hov;
                let hover_idx = if sb_hov {
                    None
                } else if star_open {
                    app.hits.iter().rposition(|h| {
                        matches!(
                            h.action,
                            Action::StarPromptAccept
                                | Action::StarPromptLater
                                | Action::StarPromptDismiss
                        ) && pt_in_rect(app.mouse_x, app.mouse_y, h.rect)
                    })
                } else if menu_open {
                    app.hits.iter().rposition(|h| {
                        matches!(h.action, Action::CardMenuExec(_))
                            && pt_in_rect(app.mouse_x, app.mouse_y, h.rect)
                    })
                } else {
                    app.hits
                        .iter()
                        .rposition(|h| pt_in_rect(app.mouse_x, app.mouse_y, h.rect))
                };
                let hover_changed = hover_idx != app.last_hover_idx;
                app.last_hover_idx = hover_idx;
                if hover_changed || info_dismissed || sb_changed {
                    app.request_repaint();
                }
                true
            }
            WM_MOUSELEAVE_MSG => {
                app.tracking_mouse_leave = false;
                let had_state = app.last_hover_idx.is_some()
                    || app.active_info.is_some()
                    || app.scrollbar_hovered
                    || app.mouse_x >= 0.0;
                app.mouse_x = -1.0;
                app.mouse_y = -1.0;
                app.last_hover_idx = None;
                app.scrollbar_hovered = false;
                app.active_info = None;
                if had_state {
                    app.request_repaint();
                }
                true
            }
            WM_ACTIVATE => {
                if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                    app.commit_cover_input();
                    let had_state = app.active_info.is_some()
                        || app.card_menu.is_some()
                        || app.last_hover_idx.is_some()
                        || app.scrollbar_hovered
                        || app.dragging_scrollbar
                        || app.dragging_cover_pos
                        || app.drag_wallpaper.is_some();
                    if app.dragging_scrollbar || app.dragging_cover_pos || app.drag_wallpaper.is_some() {
                        app.dragging_scrollbar = false;
                        app.dragging_cover_pos = false;
                        app.drag_wallpaper = None;
                        let _ = ReleaseCapture();
                    }
                    app.active_info = None;
                    app.card_menu = None;
                    app.last_hover_idx = None;
                    app.scrollbar_hovered = false;
                    app.mouse_x = -1.0;
                    app.mouse_y = -1.0;
                    app.tracking_mouse_leave = false;
                    if had_state {
                        app.request_repaint();
                    }
                }
                false
            }
            WM_LBUTTONDOWN => {
                let px = (lparam.0 & 0xFFFF) as i16 as f32;
                let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                let scale = 96.0 / app.renderer.dpi;
                app.mouse_x = px * scale;
                app.mouse_y = py * scale;
                if !app.star_prompt_open && app.card_menu.is_none() {
                    if let Some(sb) = app.scrollbar {
                        if pt_in_rect(app.mouse_x, app.mouse_y, sb.track_rect) {
                            app.active_info = None;
                            app.dragging_scrollbar = true;
                            let on_thumb = app.mouse_y >= sb.thumb_top
                                && app.mouse_y <= sb.thumb_top + sb.thumb_h;
                            if on_thumb {
                                app.drag_grab_offset = app.mouse_y - sb.thumb_top;
                            } else {
                                // Clicked on empty track: jump thumb center immediately to pointer & drag.
                                app.drag_grab_offset = sb.thumb_h * 0.5;
                                let track_h = sb.track_rect.bottom - sb.track_rect.top;
                                app.scroll_y = compute_scroll_from_drag(
                                    app.mouse_y,
                                    sb.track_rect.top,
                                    track_h,
                                    sb.thumb_h,
                                    app.drag_grab_offset,
                                    app.max_scroll,
                                );
                            }
                            let _ = SetCapture(hwnd);
                            app.request_repaint();
                            return (true, None);
                        }
                    }

                    // Clicking inside the numeric `X [ 50 ] %` coordinate input focuses it for direct typing.
                    if let Some(in_rc) = app.cover_input_rect {
                        let (vp_top, vp_bottom) = app.body_bounds;
                        if app.mouse_y >= vp_top
                            && app.mouse_y <= vp_bottom
                            && pt_in_rect(app.mouse_x, app.mouse_y, in_rc)
                        {
                            app.focus_cover_input();
                            return (true, None);
                        }
                    }
                    if app.cover_input_focused {
                        app.commit_cover_input();
                    }

                    // Dragging inside the Cover visual framing preview box pans Cover framing live.
                    if let Some(cp) = app.cover_preview {
                        let (vp_top, vp_bottom) = app.body_bounds;
                        if app.mouse_y >= vp_top
                            && app.mouse_y <= vp_bottom
                            && pt_in_rect(app.mouse_x, app.mouse_y, cp.vid_rect)
                        {
                            app.active_info = None;
                            app.dragging_cover_pos = true;
                            let crop_w = cp.crop_rect.right - cp.crop_rect.left;
                            app.cover_drag_grab_x = if cp.has_horiz_crop
                                && pt_in_rect(app.mouse_x, app.mouse_y, cp.crop_rect)
                            {
                                app.mouse_x - cp.crop_rect.left
                            } else {
                                crop_w * 0.5
                            };
                            let active_path = app.config.video_path.clone();
                            if !active_path.is_empty() {
                                let new_off = compute_cover_offset_from_drag(
                                    app.mouse_x,
                                    cp.vid_rect,
                                    cp.crop_rect,
                                    app.cover_drag_grab_x,
                                    cp.has_horiz_crop,
                                );
                                if new_off != app.config.active_cover_offset_x() {
                                    app.config.set_cover_offset_for(&active_path, new_off);
                                    app.push_cover_offset_live(false);
                                }
                            }
                            let _ = SetCapture(hwnd);
                            app.request_repaint();
                            return (true, None);
                        }
                    }

                    // Arm click-vs-drag reorder when pressing on a wallpaper card/row body
                    // (skipping child action buttons like Remove `×`, `⋯`, or Group pill).
                    if app.tab == Tab::Wallpapers && app.config.library.len() > 1 {
                        let (vp_top, vp_bottom) = app.body_bounds;
                        if app.mouse_y >= vp_top && app.mouse_y <= vp_bottom {
                            let top_action = app
                                .hits
                                .iter()
                                .rev()
                                .find(|h| pt_in_rect(app.mouse_x, app.mouse_y, h.rect))
                                .map(|h| &h.action);
                            let is_card_body_press = matches!(
                                top_action,
                                Some(Action::ApplyVideo(_))
                                    | Some(Action::ToggleVideoInActiveGroup(_))
                            );
                            // If clicking directly on the top-right group pill (`rect.width <= 62`),
                            // let it toggle immediately instead of starting a drag.
                            let on_small_pill = app
                                .hits
                                .iter()
                                .rev()
                                .find(|h| pt_in_rect(app.mouse_x, app.mouse_y, h.rect))
                                .is_some_and(|h| {
                                    matches!(h.action, Action::ToggleVideoInActiveGroup(_))
                                        && (h.rect.right - h.rect.left) <= 64.0
                                });
                            if is_card_body_press && !on_small_pill {
                                if let Some(item) = app
                                    .library_items
                                    .iter()
                                    .find(|it| pt_in_rect(app.mouse_x, app.mouse_y, it.rect))
                                    .cloned()
                                {
                                    app.drag_wallpaper = Some(LibraryDragState {
                                        source_idx: item.index,
                                        path: item.path,
                                        start_x: app.mouse_x,
                                        start_y: app.mouse_y,
                                        grab_dx: app.mouse_x - item.rect.left,
                                        grab_dy: app.mouse_y - item.rect.top,
                                        item_w: item.rect.right - item.rect.left,
                                        item_h: item.rect.bottom - item.rect.top,
                                        active: false,
                                        target_idx: item.index,
                                    });
                                    let _ = SetCapture(hwnd);
                                    return (true, None);
                                }
                            }
                        }
                    }
                }
                deferred_task = app.handle_click();
                true
            }
            WM_LBUTTONUP => {
                let px = (lparam.0 & 0xFFFF) as i16 as f32;
                let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                let scale = 96.0 / app.renderer.dpi;
                app.mouse_x = px * scale;
                app.mouse_y = py * scale;
                if app.dragging_scrollbar {
                    app.dragging_scrollbar = false;
                    let _ = ReleaseCapture();
                    app.request_repaint();
                } else if app.dragging_cover_pos {
                    app.dragging_cover_pos = false;
                    let _ = ReleaseCapture();
                    app.push_cover_offset_live(true);
                    app.request_repaint();
                } else if let Some(drag) = app.drag_wallpaper.take() {
                    let _ = ReleaseCapture();
                    if drag.active {
                        app.commit_wallpaper_reorder(drag.source_idx, drag.target_idx);
                        app.request_repaint();
                    } else {
                        deferred_task = app.handle_click();
                    }
                }
                true
            }
            WM_RBUTTONUP => {
                if app.star_prompt_open {
                    return (true, None);
                }
                let px = (lparam.0 & 0xFFFF) as i16 as f32;
                let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                let scale = 96.0 / app.renderer.dpi;
                app.mouse_x = px * scale;
                app.mouse_y = py * scale;
                if app.tab == Tab::Wallpapers {
                    let card_path = app.hits.iter().rev().find_map(|h| {
                        if !pt_in_rect(app.mouse_x, app.mouse_y, h.rect) {
                            return None;
                        }
                        match &h.action {
                            Action::ApplyVideo(p)
                            | Action::ToggleVideoInActiveGroup(p)
                            | Action::OpenCardMenu(p, _, _) => Some(p.clone()),
                            _ => None,
                        }
                    });
                    if let Some(path) = card_path {
                        if !app.missing_paths.contains(&path) {
                            app.open_card_context_menu(path, app.mouse_x, app.mouse_y);
                        } else if app.card_menu.take().is_some() {
                            app.request_repaint();
                        }
                    } else if app.card_menu.take().is_some() {
                        app.request_repaint();
                    }
                } else if app.card_menu.take().is_some() {
                    app.request_repaint();
                }
                true
            }
            WM_CAPTURECHANGED => {
                if app.dragging_scrollbar || app.dragging_cover_pos || app.drag_wallpaper.is_some() {
                    app.dragging_scrollbar = false;
                    app.dragging_cover_pos = false;
                    app.drag_wallpaper = None;
                    app.request_repaint();
                }
                true
            }
            WM_CHAR => {
                if app.cover_input_focused {
                    let ch = (wparam.0 & 0xFFFF) as u32;
                    if let Some(c) = char::from_u32(ch) {
                        if c.is_ascii_digit() {
                            if app.cover_input_replace_on_type {
                                app.cover_input_buf.clear();
                                app.cover_input_replace_on_type = false;
                            }
                            if app.cover_input_buf.len() < 3 {
                                app.cover_input_buf.push(c);
                            }
                            let cur = app.config.active_cover_offset_x();
                            let val = parse_cover_coord_input(&app.cover_input_buf, cur);
                            if app.cover_input_buf.parse::<u32>().is_ok_and(|n| n > 100) {
                                app.cover_input_buf = "100".to_string();
                            }
                            let active_path = app.config.video_path.clone();
                            if !active_path.is_empty() && val != cur {
                                app.config.set_cover_offset_for(&active_path, val);
                                app.push_cover_offset_live(false);
                            }
                            app.request_repaint();
                        }
                    }
                    true
                } else {
                    false
                }
            }
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                let shift = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
                if app.cover_input_focused {
                    match vk {
                        x if x == VK_RETURN.0 => {
                            app.commit_cover_input();
                            return (true, None);
                        }
                        x if x == VK_ESCAPE.0 => {
                            app.cancel_cover_input();
                            return (true, None);
                        }
                        x if x == VK_BACK.0 => {
                            if app.cover_input_replace_on_type {
                                app.cover_input_buf.clear();
                                app.cover_input_replace_on_type = false;
                            } else {
                                app.cover_input_buf.pop();
                            }
                            if !app.cover_input_buf.is_empty() {
                                let cur = app.config.active_cover_offset_x();
                                let val = parse_cover_coord_input(&app.cover_input_buf, cur);
                                let active_path = app.config.video_path.clone();
                                if !active_path.is_empty() && val != cur {
                                    app.config.set_cover_offset_for(&active_path, val);
                                    app.push_cover_offset_live(false);
                                }
                            }
                            app.request_repaint();
                            return (true, None);
                        }
                        x if x == VK_LEFT.0 || x == VK_DOWN.0 => {
                            app.nudge_cover_offset(if shift { -5 } else { -1 });
                            return (true, None);
                        }
                        x if x == VK_RIGHT.0 || x == VK_UP.0 => {
                            app.nudge_cover_offset(if shift { 5 } else { 1 });
                            return (true, None);
                        }
                        _ => {}
                    }
                }
                if vk == VK_ESCAPE.0 {
                    if app.dragging_cover_pos {
                        app.dragging_cover_pos = false;
                        let _ = ReleaseCapture();
                        app.request_repaint();
                    } else if app.drag_wallpaper.take().is_some() {
                        let _ = ReleaseCapture();
                        app.request_repaint();
                    } else if app.star_prompt_open {
                        app.handle_star_modal_action(Action::StarPromptLater);
                    } else if app.card_menu.take().is_some() {
                        app.last_hover_idx = None;
                        app.request_repaint();
                    } else {
                        let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                    true
                } else if ctrl {
                    let next_tab = match vk {
                        0x31 => Some(Tab::Wallpapers),
                        0x32 => Some(Tab::Playback),
                        0x33 => Some(Tab::Power),
                        0x34 => Some(Tab::System),
                        _ => None,
                    };
                    if let Some(t) = next_tab {
                        if app.tab != t {
                            app.commit_cover_input();
                            app.tab = t;
                            app.scroll_y = 0.0;
                            app.active_info = None;
                            app.card_menu = None;
                            app.toast = None;
                            if t == Tab::Power {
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
                if app.star_prompt_open {
                    return (true, None);
                }
                let raw_delta = ((wparam.0 >> 16) as u16) as i16;
                let over_cover_ctrl = app
                    .cover_input_rect
                    .is_some_and(|rc| pt_in_rect(app.mouse_x, app.mouse_y, rc))
                    || app
                        .cover_preview
                        .is_some_and(|cp| pt_in_rect(app.mouse_x, app.mouse_y, cp.vid_rect));
                if over_cover_ctrl && app.card_menu.is_none() && !app.dragging_scrollbar {
                    let shift = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
                    let step = if shift { 5 } else { 2 };
                    let delta = if raw_delta > 0 { step } else { -step };
                    app.nudge_cover_offset(delta);
                    return (true, None);
                }
                let delta = raw_delta as f32;
                app.scroll_y = (app.scroll_y - delta * 0.42).clamp(0.0, app.max_scroll);
                app.active_info = None;
                app.card_menu = None;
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
            WM_TELEMETRY_READY => {
                app.handle_telemetry_ready();
                true
            }
            WM_INSTALL_DONE => {
                app.handle_install_done();
                true
            }
            WM_DELETE_DONE => {
                app.handle_delete_done();
                true
            }
            WM_TIMER => {
                if wparam.0 == TIMER_WAVE_ANIM {
                    if app.optimizing
                        && IsWindowVisible(hwnd).as_bool()
                        && !IsIconic(hwnd).as_bool()
                    {
                        app.wave_phase = (app.wave_phase + 0.14) % (std::f32::consts::TAU * 64.0);
                        app.request_repaint();
                    } else if !app.optimizing {
                        let _ = KillTimer(hwnd, TIMER_WAVE_ANIM);
                    }
                } else if wparam.0 == TIMER_TELEMETRY_POLL
                    && IsWindowVisible(hwnd).as_bool()
                    && !IsIconic(hwnd).as_bool()
                {
                    app.request_async_telemetry();
                }
                true
            }
            WM_DESTROY => {
                let _ = KillTimer(hwnd, TIMER_WAVE_ANIM);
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
        LRESULT(if msg == WM_ERASEBKGND || msg == WM_SETCURSOR {
            1
        } else {
            0
        })
    } else {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

fn compute_scroll_from_drag(
    mouse_y: f32,
    track_top: f32,
    track_h: f32,
    thumb_h: f32,
    grab_offset: f32,
    max_scroll: f32,
) -> f32 {
    if max_scroll <= 0.0 {
        return 0.0;
    }
    let travel = (track_h - thumb_h).max(1.0);
    let desired_thumb_top = mouse_y - grab_offset;
    let frac = ((desired_thumb_top - track_top) / travel).clamp(0.0, 1.0);
    frac * max_scroll
}

/// Parses user-typed horizontal Cover coordinate text into `0..=100` (clamping `> 100` to `100`,
/// and falling back to `fallback` when empty or invalid).
fn parse_cover_coord_input(text: &str, fallback: u8) -> u8 {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return fallback.min(100);
    }
    match trimmed.parse::<u32>() {
        Ok(v) => v.min(100) as u8,
        Err(_) => fallback.min(100),
    }
}

/// Computes the full video canvas rect (`vid_rc`), the visible screen viewfinder rect (`crop_rc`),
/// and whether horizontal left/right cropping is active for the Cover framing visual preview.
fn compute_cover_preview_rects(
    slot_rc: D2D_RECT_F,
    vid_ar: f32,
    mon_ar: f32,
    cover_offset_x: u8,
) -> (D2D_RECT_F, D2D_RECT_F, bool) {
    let pad = 6.0;
    let avail_w = (slot_rc.right - slot_rc.left - pad * 2.0).max(40.0);
    let avail_h = (slot_rc.bottom - slot_rc.top - pad * 2.0).max(28.0);
    let slot_ar = avail_w / avail_h;

    let (vw, vh) = if vid_ar > slot_ar {
        (avail_w, (avail_w / vid_ar).max(20.0))
    } else {
        ((avail_h * vid_ar).max(28.0), avail_h)
    };
    let vl = slot_rc.left + (slot_rc.right - slot_rc.left - vw) * 0.5;
    let vt = slot_rc.top + (slot_rc.bottom - slot_rc.top - vh) * 0.5;
    let vid_rc = rect(vl, vt, vl + vw, vt + vh);

    if vid_ar > mon_ar + 0.005 {
        let crop_w = (vw * (mon_ar / vid_ar)).clamp(20.0, vw);
        let extra = (vw - crop_w).max(0.0);
        let frac = cover_offset_x.min(100) as f32 / 100.0;
        let cl = vl + extra * frac;
        (vid_rc, rect(cl, vt, cl + crop_w, vt + vh), true)
    } else {
        let crop_h = (vh * (vid_ar / mon_ar)).clamp(16.0, vh);
        let ct = vt + (vh - crop_h) * 0.5;
        (vid_rc, rect(vl, ct, vl + vw, ct + crop_h), false)
    }
}

/// Maps pointer X while dragging inside the Cover visual preview box into `0..=100` offset.
fn compute_cover_offset_from_drag(
    mouse_x: f32,
    vid_rc: D2D_RECT_F,
    crop_rc: D2D_RECT_F,
    grab_x: f32,
    has_horiz_crop: bool,
) -> u8 {
    let vw = (vid_rc.right - vid_rc.left).max(1.0);
    if has_horiz_crop {
        let cw = (crop_rc.right - crop_rc.left).clamp(1.0, vw);
        let travel = (vw - cw).max(1.0);
        let desired_left = mouse_x - grab_x;
        let frac = ((desired_left - vid_rc.left) / travel).clamp(0.0, 1.0);
        (frac * 100.0).round() as u8
    } else {
        let frac = ((mouse_x - vid_rc.left) / vw).clamp(0.0, 1.0);
        (frac * 100.0).round() as u8
    }
}

fn reorder_library_item(list: &mut Vec<String>, from: usize, to: usize) -> bool {
    if from >= list.len() || to >= list.len() || from == to {
        return false;
    }
    let item = list.remove(from);
    list.insert(to, item);
    true
}

fn compute_drag_target_index(
    items: &[LibraryItemGeom],
    mx: f32,
    my: f32,
    fallback: usize,
) -> usize {
    if items.is_empty() {
        return fallback;
    }
    for it in items {
        if pt_in_rect(mx, my, it.rect) {
            return it.index;
        }
    }
    let mut best_idx = fallback;
    let mut best_dist = f32::MAX;
    for it in items {
        let cx = (it.rect.left + it.rect.right) * 0.5;
        let cy = (it.rect.top + it.rect.bottom) * 0.5;
        let dx = mx - cx;
        let dy = my - cy;
        let d2 = dx * dx + dy * dy;
        if d2 < best_dist {
            best_dist = d2;
            best_idx = it.index;
        }
    }
    best_idx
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

    #[test]
    fn clipped_body_hits_never_hijack_nav_rail_or_status_bar() {
        let nav_w = NAV_W;
        let vp_bottom = 580.0 - H_STATUS;
        let mut hits = vec![
            // Nav rail item at x = 8..176, y = 64..100
            HitRegion {
                rect: rect(8.0, 64.0, 176.0, 100.0),
                action: Action::SelectTab(Tab::Wallpapers),
            },
            // Body card scrolled completely above viewport (y = -80..0)
            HitRegion {
                rect: rect(200.0, -80.0, 340.0, 0.0),
                action: Action::RemoveLibraryVideo("a.mp4".to_string()),
            },
            // Body card overlapping nav rail on left (x = 120..300, y = 50..120)
            HitRegion {
                rect: rect(120.0, 50.0, 300.0, 120.0),
                action: Action::ApplyVideo("b.mp4".to_string()),
            },
            // Body control scrolled below status bar (y = 560..610)
            HitRegion {
                rect: rect(200.0, 560.0, 400.0, 610.0),
                action: Action::ApplyVideo("c.mp4".to_string()),
            },
        ];

        clip_hit_regions_to_viewport(&mut hits, 1, nav_w + 1.0, 0.0, 820.0, vp_bottom);

        // Clicking nav item at (140, 80) must hit the nav rail tab, NOT the overlapping body item!
        let nav_hit = hits
            .iter()
            .rev()
            .find(|h| pt_in_rect(140.0, 80.0, h.rect))
            .map(|h| &h.action);
        assert!(matches!(nav_hit, Some(Action::SelectTab(Tab::Wallpapers))));

        // Clicking visible portion of card b at (240, 80) still hits card b.
        let body_hit = hits
            .iter()
            .rev()
            .find(|h| pt_in_rect(240.0, 80.0, h.rect))
            .map(|h| &h.action);
        assert!(matches!(body_hit, Some(Action::ApplyVideo(ref p)) if p == "b.mp4"));

        // Clicking inside the status bar at (240, 566) must hit nothing.
        assert!(hits.iter().rev().find(|h| pt_in_rect(240.0, 566.0, h.rect)).is_none());
    }

    #[test]
    fn nav_rail_collapses_below_threshold_and_centers_wide_content() {
        assert_eq!(compute_nav_width(600.0), NAV_W_COMPACT);
        assert_eq!(compute_nav_width(719.0), NAV_W_COMPACT);
        assert_eq!(compute_nav_width(720.0), NAV_W);
        assert_eq!(compute_nav_width(820.0), NAV_W);

        // 1280 DIP wide window centers 880 DIP content in remaining area
        let (cx, cw) = compute_content_area(1280.0, NAV_W);
        assert_eq!(cw, CONTENT_MAX_W);
        assert!((cx - 292.0).abs() < 0.01);
    }

    #[test]
    fn info_popover_meets_wcag_aa_contrast_on_all_themes_including_win11_dark() {
        fn lum(c: D2D1_COLOR_F) -> f32 {
            let lin = |v: f32| {
                if v <= 0.03928 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
        }
        for style in [UiThemeStyle::Warm, UiThemeStyle::Ocean, UiThemeStyle::Win11] {
            for dark in [false, true] {
                let p = match style {
                    UiThemeStyle::Warm => {
                        if dark {
                            ThemePalette::warm_dark_palette()
                        } else {
                            ThemePalette::warm_light_palette()
                        }
                    }
                    UiThemeStyle::Ocean => {
                        if dark {
                            ThemePalette::ocean_dark_palette()
                        } else {
                            ThemePalette::ocean_light_palette()
                        }
                    }
                    UiThemeStyle::Win11 => {
                        if dark {
                            ThemePalette::win11_dark_palette()
                        } else {
                            ThemePalette::win11_light_palette()
                        }
                    }
                };
                let bg = popover_bg_color(&p);
                let l1 = lum(bg);
                let l2 = lum(p.text_primary);
                let ratio = (l1.max(l2) + 0.05) / (l1.min(l2) + 0.05);
                assert!(
                    ratio >= 4.5,
                    "popover contrast too low for {:?} dark={}: {:.2}:1",
                    style,
                    dark,
                    ratio
                );
            }
        }
    }

    #[test]
    fn scrollbar_drag_maps_top_mid_bottom_and_clamps_cleanly() {
        // track_top=50, track_h=400, thumb_h=80 -> travel=320, max_scroll=640
        assert_eq!(compute_scroll_from_drag(50.0, 50.0, 400.0, 80.0, 0.0, 640.0), 0.0);
        assert_eq!(compute_scroll_from_drag(210.0, 50.0, 400.0, 80.0, 0.0, 640.0), 320.0);
        assert_eq!(compute_scroll_from_drag(370.0, 50.0, 400.0, 80.0, 0.0, 640.0), 640.0);
        // Grabbed at thumb center (offset=40): mouse_y=250 -> thumb_top=210 -> 50%
        assert_eq!(compute_scroll_from_drag(250.0, 50.0, 400.0, 80.0, 40.0, 640.0), 320.0);
        // Out-of-bounds drags clamp cleanly to [0, max_scroll]
        assert_eq!(compute_scroll_from_drag(-100.0, 50.0, 400.0, 80.0, 20.0, 640.0), 0.0);
        assert_eq!(compute_scroll_from_drag(999.0, 50.0, 400.0, 80.0, 20.0, 640.0), 640.0);
    }

    #[test]
    fn card_menu_rect_clamps_inside_window_viewport() {
        let win_w = 620.0;
        let win_h = 512.0;
        let mw = 210.0;
        let mh = 180.0;

        // Normal top-left click opens down-right from anchor.
        let r1 = compute_card_menu_rect(100.0, 120.0, mw, mh, win_w, win_h);
        assert_eq!(r1.left, 100.0);
        assert_eq!(r1.top, 120.0);
        assert_eq!(r1.right, 310.0);
        assert_eq!(r1.bottom, 300.0);

        // Near bottom-right corner flips up-left and stays strictly inside viewport..status_bar.
        let r2 = compute_card_menu_rect(590.0, 470.0, mw, mh, win_w, win_h);
        assert!(r2.left >= 8.0 && r2.right <= win_w - 8.0);
        assert!(r2.top >= 8.0 && r2.bottom <= win_h - H_STATUS - 6.0);
        assert!(r2.left < 590.0 && r2.top < 470.0);
    }

    #[test]
    fn star_modal_rect_centers_and_clamps_cleanly() {
        let r = compute_star_modal_rect(720.0, 560.0);
        assert_eq!(r.right - r.left, 404.0);
        assert_eq!(r.bottom - r.top, 250.0);
        assert!(r.left >= 12.0 && r.right <= 720.0 - 12.0);
        assert!(r.top >= 12.0 && r.bottom <= 560.0 - 12.0);

        // Compact window still stays inside viewport cleanly.
        let small = compute_star_modal_rect(360.0, 320.0);
        assert!(small.left >= 12.0 && small.right <= 360.0 - 12.0);
        assert!(small.top >= 12.0 && small.bottom <= 320.0 - 12.0);
    }

    #[test]
    fn wallpaper_drag_reorder_and_target_hit_work_in_grid_and_list() {
        let mut lib = vec![
            "a.mp4".to_string(),
            "b.mp4".to_string(),
            "c.mp4".to_string(),
            "d.mp4".to_string(),
        ];
        assert!(reorder_library_item(&mut lib, 0, 2));
        assert_eq!(lib, vec!["b.mp4", "c.mp4", "a.mp4", "d.mp4"]);
        assert!(reorder_library_item(&mut lib, 3, 1));
        assert_eq!(lib, vec!["b.mp4", "d.mp4", "c.mp4", "a.mp4"]);
        assert!(!reorder_library_item(&mut lib, 1, 1));
        assert!(!reorder_library_item(&mut lib, 9, 0));

        // 2x2 Grid layout hit & nearest-center fallback
        let grid = vec![
            LibraryItemGeom { index: 0, path: "a".into(), rect: rect(10.0, 100.0, 190.0, 200.0) },
            LibraryItemGeom { index: 1, path: "b".into(), rect: rect(200.0, 100.0, 380.0, 200.0) },
            LibraryItemGeom { index: 2, path: "c".into(), rect: rect(10.0, 210.0, 190.0, 310.0) },
            LibraryItemGeom { index: 3, path: "d".into(), rect: rect(200.0, 210.0, 380.0, 310.0) },
        ];
        assert_eq!(compute_drag_target_index(&grid, 250.0, 150.0, 0), 1);
        assert_eq!(compute_drag_target_index(&grid, 50.0, 260.0, 0), 2);
        // Pointer in gap between (0) and (2) picks closest center
        assert_eq!(compute_drag_target_index(&grid, 100.0, 206.0, 0), 2);
    }

    #[test]
    fn cover_preview_box_tracks_left_center_right_and_drag_mapping() {
        let slot = rect(400.0, 100.0, 620.0, 188.0);
        // 21:9 ultrawide video on 16:9 screen -> horizontal crop active
        let (vid_l, crop_l, horiz) = compute_cover_preview_rects(slot, 21.0 / 9.0, 16.0 / 9.0, 0);
        assert!(horiz);
        assert!((crop_l.left - vid_l.left).abs() < 0.01);
        assert!(crop_l.right < vid_l.right - 10.0);

        let (vid_c, crop_c, _) = compute_cover_preview_rects(slot, 21.0 / 9.0, 16.0 / 9.0, 50);
        let left_margin = crop_c.left - vid_c.left;
        let right_margin = vid_c.right - crop_c.right;
        assert!((left_margin - right_margin).abs() < 0.1);

        let (vid_r, crop_r, _) = compute_cover_preview_rects(slot, 21.0 / 9.0, 16.0 / 9.0, 100);
        assert!((crop_r.right - vid_r.right).abs() < 0.01);

        // Dragging from center of crop box to far left / far right maps accurately to 0 / 100
        let cw = crop_c.right - crop_c.left;
        assert_eq!(compute_cover_offset_from_drag(vid_c.left, vid_c, crop_c, cw * 0.5, true), 0);
        assert_eq!(
            compute_cover_offset_from_drag(vid_c.left + (vid_c.right - vid_c.left) * 0.5, vid_c, crop_c, cw * 0.5, true),
            50
        );
        assert_eq!(compute_cover_offset_from_drag(vid_c.right, vid_c, crop_c, cw * 0.5, true), 100);

        // Coordinate numeric text parser clamps cleanly to 0..=100
        assert_eq!(parse_cover_coord_input("0", 50), 0);
        assert_eq!(parse_cover_coord_input("37", 50), 37);
        assert_eq!(parse_cover_coord_input("100", 50), 100);
        assert_eq!(parse_cover_coord_input("250", 50), 100);
        assert_eq!(parse_cover_coord_input("", 42), 42);
    }
}
