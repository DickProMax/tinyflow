mod actions;
mod media_info;
mod overlays;
mod pages_playback;
mod pages_power;
mod pages_system;
mod pages_wallpapers;
mod state;
mod wnd_proc;

pub mod flow_progress;
pub mod metrics;
pub mod renderer;
pub mod theme;
pub mod thumbnails;
pub mod tray_menu;
pub mod widgets;

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::Arc;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromPoint, MonitorFromRect,
    MonitorFromWindow, ScreenToClient, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTOPRIMARY, PAINTSTRUCT,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForMonitor, GetDpiForWindow, GetSystemMetricsForDpi,
    MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
    VK_BACK, VK_CONTROL, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR,
    VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::{
    DragAcceptFiles, DragFinish, DragQueryFileW, SHFileOperationW, FOF_ALLOWUNDO,
    FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FO_DELETE, HDROP, SHFILEOPSTRUCTW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW, FindWindowW,
    GetClientRect, GetMessageW, IsIconic, IsWindowVisible, IsZoomed, KillTimer, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassExW, SendMessageW,
    SetCursor, SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, TranslateMessage, HICON,
    HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT,
    HTTOPRIGHT, ICON_BIG, ICON_SMALL, IDC_ARROW, IDC_HAND, IDC_IBEAM, MINMAXINFO, MSG,
    NCCALCSIZE_PARAMS, SHOW_WINDOW_CMD, SM_CXFRAME, SM_CXPADDEDBORDER, SM_CYFRAME,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOZORDER, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOW,
    WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_DESTROY,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_DROPFILES, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCALCSIZE, WM_NCHITTEST,
    WM_NCLBUTTONDBLCLK, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_SETICON, WM_SETTINGCHANGE,
    WM_SIZE, WM_TIMER, WINDOW_STYLE, WNDCLASSEXW, WS_CLIPCHILDREN, WS_EX_ACCEPTFILES,
    WS_EX_NOREDIRECTIONBITMAP, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_THICKFRAME,
};

/// Borderless resizable Win11 shell style WITHOUT `WS_CAPTION` / `WS_SYSMENU` so DWM never paints
/// ghost native minimize/maximize/close buttons behind our transparent Mica custom titlebar, while
/// preserving Win11 Mica (`DWMSBT_MAINWINDOW`), rounded corners, drop shadow, edge resize & Snap.
const SETTINGS_WIN_STYLE: WINDOW_STYLE = WINDOW_STYLE(
    WS_OVERLAPPED.0 | WS_THICKFRAME.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0 | WS_CLIPCHILDREN.0,
);

use crate::config::{
    format_hex_rgb, is_mp4_file, is_supported_video_file, parse_hex_rgb, set_autostart_enabled,
    AppConfig, BatteryPolicy, CustomThemeMode, CustomThemeSpec, ImportResolution, OcclusionMode,
    PlaybackMode, PlaylistOrder, PlaylistScheduler, ScaleMode, UiLayout, UiThemeStyle, PLAYLIST_ON_BOOT,
    PLAYLIST_ON_VIDEO_END,
};
use crate::i18n::{localized_engine_state, tr, Lang, LanguageSetting};
use crate::icon::{create_window_icons, render_app_icon_bgra};
use crate::install::{
    copy_text_to_clipboard, detect_install_status, install_self, open_github_star_page,
    open_install_folder, open_releases_page, read_text_from_clipboard, InstallStatus, APP_VERSION,
    GITHUB_REPO_URL,
};
use crate::ipc::{self, DaemonTelemetry};
use crate::monitor::occlusion::enumerate_running_window_apps;
use crate::tray::{pick_executable_name, pick_video_files};
use metrics::{
    CAPTION_BTN_W, CONTENT_MAX_W, DEFAULT_H_DIP, DEFAULT_W_DIP, H_CTRL, H_ROW, H_ROW_COMPACT,
    H_STATUS, H_TITLEBAR, MIN_H_DIP, MIN_W_DIP, NAV_COLLAPSE_BELOW, NAV_ITEM_H, NAV_W,
    NAV_W_COMPACT, PAGE_PAD_TOP, PAGE_PAD_X, R_CARD, R_CTRL, R_INNER, R_OVERLAY, SECTION_GAP, SP_1,
    SP_2, SP_3, SP_4, SP_5, WALLPAPERS_MAX_W,
};
use renderer::D2DRenderer;
use theme::{apply_win11_mica, rgb_u32, rgba, ThemePalette};
use thumbnails::{ThumbnailLoader, WM_THUMBNAIL_READY};
use widgets::{
    measure_segmented_width, measure_settings_segmented_row_height,
    measure_settings_slider_row_height, strip_legacy_icon_prefix, ButtonKind, InfoBarKind,
};

const SETTINGS_CLASS: PCWSTR = w!("TinyFlowSettingsWindow");
const BRAND_ICON_KEY: &str = "__tinyflow_brand_icon__";
const TIMER_TELEMETRY_POLL: usize = 101;
const TIMER_WAVE_ANIM: usize = 102;
const TIMER_UI_ANIM: usize = 103;
const TIMER_TOAST: usize = 104;
const TIMER_COVER_SAVE: usize = 105;
const NAV_ANIM_MS: f32 = 167.0;
const TOGGLE_ANIM_MS: f32 = 150.0;
const TOGGLE_ID_TRANSCODE_CROP: u8 = 1;
const TOGGLE_ID_BATTERY_SAVER: u8 = 2;
const TOGGLE_ID_PREFER_IGPU: u8 = 3;
const TOGGLE_ID_ECO_QOS: u8 = 4;
const TOGGLE_ID_FS_HIBERNATE: u8 = 5;
const TOGGLE_ID_AUTOSTART: u8 = 6;
const TOGGLE_ID_STATIC_SYNC: u8 = 7;
const TOGGLE_ID_HOTKEYS: u8 = 8;
const TOGGLE_ID_SCREENSAVER_CLOCK: u8 = 9;
const WM_OPTIMIZE_DONE: u32 = WM_APP + 41;
const WM_TELEMETRY_READY: u32 = WM_APP + 43;
const WM_INSTALL_DONE: u32 = WM_APP + 44;
const WM_DELETE_DONE: u32 = WM_APP + 45;
const WM_MEDIA_READY: u32 = WM_APP + 46;
const WM_MOUSELEAVE_MSG: u32 = 0x02A3;
const SCREENSAVER_IDLE_STEP_SECS: u32 = 30;
const SCREENSAVER_IDLE_MAX_STEPS: u32 = 60; // 60 * 30s = 30m
const BITRATE_SLIDER_MIN: u32 = 10;
const BITRATE_SLIDER_AUTO: u32 = 96; // 10..=95 => 10%..=95%, 96 => Auto (0 in config)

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
    SetCustomThemePreset(u32, u32),
    SetCustomThemeMode(CustomThemeMode),
    SelectCustomColorTarget(CustomColorField),
    ResetCustomTheme,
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
    SetCoverOffsetY(u8),
    SetPlaybackMode(PlaybackMode),
    SetFpsCap(u32),
    SetSpeedPercent(u32),
    SetDimPercent(u8),
    PreviewScreensaver,
    ToggleScreensaverClock,
    ToggleTranscodeCrop,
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
    CopyDiagnostics,
    WindowMinimize,
    WindowToggleMaximize,
    WindowClose,
    StarPromptAccept,
    StarPromptLater,
    StarPromptDismiss,
    ReattachDesktop,
    TrimVram,
    QuitDaemon,
    ToggleInfo(String, f32, f32),
    OpenCardMenu(String, f32, f32),
    OpenGroupMenu(f32, f32),
    CardMenuExec(CardMenuCmd),
}

pub(super) struct HitRegion {
    pub rect: D2D_RECT_F,
    pub action: Action,
}

pub(super) struct SettingsApp {
    hwnd: HWND,
    pub(super) renderer: D2DRenderer,
    pub(super) palette: ThemePalette,
    config: AppConfig,
    last_saved_config: AppConfig,
    pub(super) lang: Lang,
    telemetry: Option<DaemonTelemetry>,
    install_status: InstallStatus,
    thumbs: ThumbnailLoader,
    tab: Tab,
    pub(super) mouse_x: f32,
    pub(super) mouse_y: f32,
    pub(super) mouse_down: bool,
    pub(super) hits: Vec<HitRegion>,
    icon_big: Option<HICON>,
    icon_small: Option<HICON>,
    media: media_info::MediaCache,
    missing_paths: HashSet<String>,
    running_apps: Vec<String>,
    editing_group: bool,
    tracking_mouse_leave: bool,
    last_hover_idx: Option<usize>,
    viewport: ScrollDragState,
    cover: CoverFramingState,
    custom_theme: CustomThemeEditorState,
    sliders: SliderInteractionState,
    overlays: OverlayState,
    jobs: AsyncJobsState,
    anims: UiAnimState,
}

/// Modal dialogs, window-state transitions, and OS-blocking tasks MUST execute outside
/// `SETTINGS_APP`'s `RefCell` borrow, because Win32 calls like `ShowWindow` and modal loops
/// (`IFileOpenDialog::Show`, `MessageBoxW`) synchronously dispatch `WM_SIZE`, `WM_ENABLE`,
/// `WM_ACTIVATE`, `WM_PAINT`, etc. back into `settings_wnd_proc`.
#[allow(clippy::enum_variant_names)]
enum DeferredUiTask {
    ShowWindowCmd { hwnd: HWND, cmd: SHOW_WINDOW_CMD },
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
            SETTINGS_WIN_STYLE,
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
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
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
        let mut last_saved_config = config.clone();
        let seed_error = if config.seed_builtin_default_wallpaper() {
            config.save_diff_from(&mut last_saved_config).err()
        } else {
            None
        };
        let lang = config.language.resolve();

        let palette = ThemePalette::from_config(config.ui_theme, config.custom_theme);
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

        let thumbs = ThumbnailLoader::new(hwnd);
        let mut missing_paths = HashSet::new();
        for path in &config.library {
            if !Path::new(path).exists() {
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
            last_saved_config,
            lang,
            telemetry,
            install_status,
            thumbs,
            tab: Tab::Wallpapers,
            mouse_x: -1.0,
            mouse_y: -1.0,
            mouse_down: false,
            hits: Vec::new(),
            icon_big,
            icon_small,
            media: media_info::MediaCache::new(hwnd),
            missing_paths,
            running_apps,
            editing_group: false,
            tracking_mouse_leave: false,
            last_hover_idx: None,
            viewport: ScrollDragState::default(),
            cover: CoverFramingState::default(),
            custom_theme: CustomThemeEditorState::default(),
            sliders: SliderInteractionState::default(),
            overlays: OverlayState {
                star_prompt_open,
                star_prompt_checked_live: star_prompt_open,
                ..Default::default()
            },
            jobs: AsyncJobsState::default(),
            anims: UiAnimState::default(),
        };
        if let Some(err) = seed_error {
            app.show_error(format!("{} · {err}", tr(app.lang).toast_save_failed));
        }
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
    let _ = AdjustWindowRectExForDpi(&mut rc, SETTINGS_WIN_STYLE, false, ex_style, dpi);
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
    let _ = AdjustWindowRectExForDpi(&mut rc, SETTINGS_WIN_STYLE, false, ex_style, dpi);
    let w = (rc.right - rc.left).min((work_w - 24).max(480));
    let h = (rc.bottom - rc.top).min((work_h - 24).max(360));
    let x = mi.rcWork.left + (work_w - w) / 2;
    let y = mi.rcWork.top + (work_h - h) / 2;
    let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
}

impl SettingsApp {
    fn show_error(&mut self, message: impl Into<String>) {
        self.set_notice(message.into(), true);
    }

    fn show_toast(&mut self, message: impl Into<String>) {
        self.set_notice(message.into(), false);
    }

    fn set_notice(&mut self, message: String, error: bool) {
        self.overlays.toast = Some(message);
        self.overlays.toast_error = error;
        unsafe {
            let _ = SetTimer(self.hwnd, TIMER_TOAST, if error { 8500 } else { 3200 }, None);
        }
        self.request_repaint();
    }

    fn request_repaint(&self) {
        unsafe {
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    fn request_async_telemetry(&mut self) {
        if self.jobs.telemetry_rx.is_none() {
            self.send_ipc_async_and_refresh("STATUS", false);
        }
    }

    fn send_ipc_async_and_refresh(&mut self, cmd: &'static str, auto_start_if_offline: bool) {
        let (tx, rx) = mpsc::channel();
        self.jobs.telemetry_rx = Some(rx);
        let hwnd_raw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let mut result = ipc::send_command(cmd);
            if result.is_none() && auto_start_if_offline {
                if let Ok(exe) = std::env::current_exe() {
                    if std::process::Command::new(exe).arg("--silent").spawn().is_ok() {
                        // Retry the original command once the engine is listening,
                        // including the first screensaver preview after startup.
                        for _ in 0..8 {
                            std::thread::sleep(std::time::Duration::from_millis(80));
                            result = ipc::send_command(cmd);
                            if result.is_some() {
                                break;
                            }
                        }
                    }
                }
            }
            let accepted = result.as_deref().is_some_and(|text| text.trim() == "OK");
            let telemetry = if cmd == "STATUS" {
                result.as_deref().filter(|text| !text.is_empty()).map(DaemonTelemetry::deserialize)
            } else {
                ipc::query_telemetry()
            };
            let _ = tx.send(EngineReply { telemetry, command: cmd, accepted, auto_start: auto_start_if_offline });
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
        let Some(rx) = self.jobs.telemetry_rx.as_ref() else {
            return;
        };
        let response = rx.try_recv();
        // An earlier request can post a completion while a newer command is in flight.
        if matches!(response, Err(mpsc::TryRecvError::Empty)) {
            return;
        }
        self.jobs.telemetry_rx = None;
        if let Ok(reply) = response {
            let fresh = reply.telemetry;
            let s = tr(self.lang);
            if !reply.accepted && reply.command != "STATUS" {
                if reply.command != "RELOAD" || reply.auto_start {
                    self.show_error(s.daemon_offline_short);
                } else if self.overlays.toast.as_deref() == Some(s.toast_saved) {
                    self.show_toast(s.toast_saved_offline);
                }
            } else {
                match reply.command {
                    "REATTACH" => self.show_toast(s.toast_reattached),
                    "TRIM" => self.show_toast(s.toast_trimmed),
                    "NEXT" => self.show_toast(s.toast_switched_next),
                    "RELOAD" if reply.auto_start && self.overlays.toast.is_none() => {
                        self.show_toast(s.toast_engine_started);
                    }
                    _ => {}
                }
            }
            let mut need_repaint = false;
            if let Some(ref tele) = fresh {
                if tele.usage_seconds > self.config.usage_seconds {
                    self.config.usage_seconds = tele.usage_seconds;
                }
                if !self.overlays.star_prompt_checked_live {
                    self.overlays.star_prompt_checked_live = true;
                    if !self.overlays.star_prompt_open && self.config.should_show_star_prompt(tele.usage_seconds)
                    {
                        self.overlays.star_prompt_open = true;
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
        self.jobs.installing = false;
        let Some(rx) = self.jobs.install_rx.take() else {
            return;
        };
        if let Ok(result) = rx.try_recv() {
            match result {
                Ok(_) => {
                    self.install_status = detect_install_status();
                    self.config.dismiss_install_banner = true;
                    if !self.save_ui_config() {
                        return;
                    }
                    self.show_toast(tr(self.lang).toast_installed);
                    self.request_async_telemetry();
                }
                Err(e) => {
                    self.show_error(e);
                }
            }
            self.request_repaint();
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
            self.request_repaint();
        }
    }

    fn ensure_ui_anim_timer(&mut self) {
        if !self.anims.timer_active {
            unsafe {
                let _ = SetTimer(self.hwnd, TIMER_UI_ANIM, 16, None);
            }
            self.anims.timer_active = true;
        }
    }

    fn tick_ui_animations(&mut self) -> bool {
        let now = std::time::Instant::now();
        let mut active = false;
        if let Some((_, _, started)) = self.anims.nav_pill {
            if now.duration_since(started).as_secs_f32() * 1000.0 >= NAV_ANIM_MS {
                self.anims.nav_pill = None;
            } else {
                active = true;
            }
        }
        self.anims.toggles.retain(|_, (_, _, started)| {
            now.duration_since(*started).as_secs_f32() * 1000.0 < TOGGLE_ANIM_MS
        });
        if !self.anims.toggles.is_empty() {
            active = true;
        }
        if !active && self.anims.timer_active {
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_UI_ANIM);
            }
            self.anims.timer_active = false;
        }
        active
    }

    fn current_nav_pill_y(&self, body_top: f32) -> Option<f32> {
        let (from_y, to_y, started) = self.anims.nav_pill?;
        let raw = (started.elapsed().as_secs_f32() * 1000.0 / NAV_ANIM_MS).clamp(0.0, 1.0);
        let eased = widgets::ease_out_cubic(raw);
        let y = from_y + (to_y - from_y) * eased;
        Some(y.max(body_top))
    }

    fn start_toggle_anim(&mut self, id: u8, new_on: bool) {
        let from = self
            .toggle_anim_progress(id, !new_on)
            .unwrap_or(if !new_on { 1.0 } else { 0.0 });
        let to = if new_on { 1.0 } else { 0.0 };
        self.anims.toggles
            .insert(id, (from, to, std::time::Instant::now()));
        self.ensure_ui_anim_timer();
    }

    fn toggle_anim_progress(&self, id: u8, _current_on: bool) -> Option<f32> {
        let &(from, to, started) = self.anims.toggles.get(&id)?;
        let raw = (started.elapsed().as_secs_f32() * 1000.0 / TOGGLE_ANIM_MS).clamp(0.0, 1.0);
        Some(from + (to - from) * widgets::ease_out_cubic(raw))
    }

    /// Keeps the DirectComposition swapchain and DPI strictly synced to the live HWND client rect
    /// before every frame, acting as a self-healing guard against any missed or coalesced `WM_SIZE`.
    fn sync_renderer_to_client_rect(&mut self) {
        unsafe {
            let mut cr = RECT::default();
            if GetClientRect(self.hwnd, &mut cr).is_ok() {
                let cw = (cr.right - cr.left).max(0) as u32;
                let ch = (cr.bottom - cr.top).max(0) as u32;
                let dpi = GetDpiForWindow(self.hwnd).max(96) as f32;
                if cw > 0
                    && ch > 0
                    && (cw != self.renderer.width_px
                        || ch != self.renderer.height_px
                        || (dpi - self.renderer.dpi).abs() > 0.5)
                {
                    let _ = self.renderer.resize(cw, ch, dpi);
                }
            }
        }
    }

    fn render(&mut self) {
        self.sync_renderer_to_client_rect();
        self.thumbs.begin_frame(|path, w, h, bgra| {
            self.renderer.upload_thumbnail(path, w, h, bgra)
        });
        if let Some(drag) = &self.viewport.drag_wallpaper {
            self.thumbs.request(&drag.path);
        }

        let w = self.renderer.width_dip();
        let h = self.renderer.height_dip();
        let body_bottom = (h - H_STATUS).max(H_TITLEBAR + 80.0);
        let nav_w = compute_nav_width(w);

        self.hits.clear();
        self.viewport.library_items.clear();
        self.cover.preview = None;
        self.cover.input_rect = None;
        self.custom_theme.accent_rect = None;
        self.custom_theme.surface_rect = None;
        self.sliders.screensaver = None;
        self.sliders.bitrate = None;
        self.sliders.rgb = [None; 3];
        self.renderer.begin_frame();
        self.renderer.draw_ambient_flow_backdrop(
            w,
            h,
            nav_w,
            H_TITLEBAR,
            body_bottom,
            &self.palette,
        );

        self.draw_titlebar(w);
        self.draw_nav_rail(nav_w, H_TITLEBAR, body_bottom);
        let shell_hit_count = self.hits.len();

        // Pin progress above the scrolling content. Clip, hit testing, drag targets
        // and the scrollbar all use the same remaining viewport.
        let (content_x, content_w) = compute_content_area_for_tab(w, nav_w, self.tab);
        let body_top = if self.jobs.optimizing && body_bottom - H_TITLEBAR >= 128.0 {
            self.draw_flow_progress_card(content_x, H_TITLEBAR + SP_2, content_w)
        } else {
            H_TITLEBAR
        };
        let body_h = body_bottom - body_top;
        self.viewport.body_bounds = (body_top, body_bottom);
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

        let y_body = body_top + PAGE_PAD_TOP - self.viewport.scroll_y;
        let s = tr(self.lang);
        let end_y = match self.tab {
            Tab::Wallpapers => {
                let has_active_group = (!self.config.library.is_empty()
                    || !self.config.groups.is_empty())
                    && !self.config.active_group.is_empty()
                    && self.config.active_group_ref().is_some();
                let import_kind = if has_active_group || self.config.library.is_empty() {
                    ButtonKind::Secondary
                } else {
                    ButtonKind::Primary
                };
                let y_p = self.draw_page_header(
                    content_x,
                    y_body,
                    content_w,
                    s.tab_wallpapers,
                    Some(("\u{E710}", s.btn_import, import_kind, Action::ImportVideo)),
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
                self.draw_playback_page(content_x, y_p, content_w)
            }
            Tab::Power => {
                let y_p = self.draw_page_header(
                    content_x,
                    y_body,
                    content_w,
                    s.tab_power,
                    None,
                );
                self.draw_power_page(content_x, y_p, content_w)
            }
            Tab::System => {
                let y_p = self.draw_page_header(
                    content_x,
                    y_body,
                    content_w,
                    s.tab_system,
                    None,
                );
                self.draw_system_page(content_x, y_p, content_w)
            }
        };

        // Keep the exact playing variant warm for the crop preview, even when its card
        // uses a different source image or has scrolled offscreen.
        if matches!(self.tab, Tab::Wallpapers | Tab::Playback)
            && self.config.scale_mode == ScaleMode::Cover
            && !self.missing_paths.contains(&self.config.video_path)
        {
            self.thumbs.request(&self.config.video_path);
        }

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

        let total_h = (end_y - y_body) + 20.0;
        self.viewport.max_scroll = (total_h - body_h).max(0.0);
        let mut scroll_clamped = false;
        if self.viewport.scroll_y > self.viewport.max_scroll {
            self.viewport.scroll_y = self.viewport.max_scroll;
            scroll_clamped = true;
        }

        if self.viewport.max_scroll > 4.0 {
            let track_top = body_top + 6.0;
            let track_h = (body_h - 12.0).max(24.0);
            let thumb_h = ((body_h / total_h) * track_h).clamp(28.0, track_h);
            let travel = (track_h - thumb_h).max(1.0);
            let thumb_y = track_top + (self.viewport.scroll_y / self.viewport.max_scroll) * travel;
            let track_rect = rect(w - 13.0, track_top, w - 1.0, track_top + track_h);
            self.viewport.scrollbar = Some(ScrollbarGeom {
                track_rect,
                thumb_top: thumb_y,
                thumb_h,
            });
            let active = self.viewport.dragging_scrollbar || self.viewport.scrollbar_hovered;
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
                    if self.viewport.dragging_scrollbar {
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
            self.viewport.scrollbar = None;
            self.viewport.dragging_scrollbar = false;
            self.viewport.scrollbar_hovered = false;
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
        for key in self.thumbs.finish_frame() {
            self.renderer.evict_thumbnail(&key);
        }
        if device_lost {
            self.recover_renderer();
        } else if scroll_clamped {
            // Re-render once with the newly clamped scroll_y so content, hits, and thumb stay aligned.
            self.request_repaint();
        }
    }

    fn commit_wallpaper_reorder(&mut self, from: usize, to: usize, path: &str) {
        if reorder_wallpaper(&mut self.config, from, to, path) && self.save_ui_config() {
            self.send_ipc_async_and_refresh("RELOAD", false);
        }
    }

    fn draw_wallpaper_drag_ghost(&self, win_w: f32, win_h: f32) {
        let Some(ref drag) = self.viewport.drag_wallpaper else {
            return;
        };
        if !drag.active
            || !in_library_viewport(
                &self.viewport.library_items,
                self.viewport.body_bounds,
                self.mouse_x,
                self.mouse_y,
            )
        {
            return;
        }
        let p = self.palette;
        let gw = drag.item_w.min(win_w - 24.0).max(120.0);
        let gh = drag.item_h.clamp(48.0, 180.0);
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
        let card_h = 36.0;
        let crc = rect(x, y, x + w, y + card_h);
        self.renderer.fill_glass(crc, 8.0, p.card_bg, p.glass_rim);
        self.renderer
            .stroke_round_rect(crc, 8.0, p.card_border, 1.0);

        let (frac, idx) = self.jobs.optimize_progress.as_ref()
            .map(|pr| (pr.fraction(), pr.file_idx.load(Ordering::Relaxed)))
            .unwrap_or((0.0, 1));
        let pct = (frac * 100.0).floor() as u32;
        let title = self.jobs.optimize_labels.get(idx.saturating_sub(1) as usize)
            .map(String::as_str)
            .unwrap_or_default();
        self.renderer.draw_text(
            title,
            rect(x + SP_3, y + 2.0, x + w - 58.0, y + 20.0),
            &self.renderer.font_small,
            p.text_primary,
            false,
            false,
            true,
        );
        self.renderer.draw_text(
            &format!("{}%", pct),
            rect(x + w - 56.0, y + 2.0, x + w - SP_3, y + 20.0),
            &self.renderer.font_body_semi,
            p.accent,
            false,
            true,
            true,
        );

        let track = rect(x + SP_3, y + 21.0, x + w - SP_3, y + 30.0);
        self.renderer
            .draw_flow_progress(track, frac, self.jobs.wave_phase, &p);

        y + card_h + SP_1
    }

    fn draw_titlebar(&mut self, w: f32) {
        let p = self.palette;
        let btn_total_w = CAPTION_BTN_W * 3.0;
        let zoomed = unsafe { IsZoomed(self.hwnd).as_bool() };
        let btns = [
            ("\u{E921}", false, Action::WindowMinimize),
            (
                if zoomed { "\u{E923}" } else { "\u{E922}" },
                false,
                Action::WindowToggleMaximize,
            ),
            ("\u{E8BB}", true, Action::WindowClose),
        ];
        for (idx, (glyph, is_close, act)) in btns.into_iter().enumerate() {
            let bx = w - btn_total_w + idx as f32 * CAPTION_BTN_W;
            let brc = rect(bx, 0.0, bx + CAPTION_BTN_W, H_TITLEBAR);
            let hov = pt_in_rect(self.mouse_x, self.mouse_y, brc);
            let pressed = self.mouse_down && hov;
            let text_col = if is_close {
                if pressed {
                    self.renderer
                        .fill_round_rect(brc, 0.0, rgba(196, 43, 28, 0.85));
                    rgba(255, 255, 255, 0.92)
                } else if hov {
                    self.renderer
                        .fill_round_rect(brc, 0.0, rgba(196, 43, 28, 1.0));
                    rgba(255, 255, 255, 1.0)
                } else {
                    p.text_secondary
                }
            } else {
                if pressed {
                    self.renderer.fill_round_rect(brc, 0.0, p.nav_pressed);
                } else if hov {
                    self.renderer.fill_round_rect(brc, 0.0, p.nav_hover);
                }
                if hov {
                    p.text_primary
                } else {
                    p.text_secondary
                }
            };
            self.renderer.draw_text(
                glyph,
                brc,
                &self.renderer.font_icon_caption,
                text_col,
                true,
                false,
                true,
            );
            self.hits.push(HitRegion {
                rect: brc,
                action: act,
            });
        }
    }

    fn draw_nav_rail(&mut self, nav_w: f32, body_top: f32, rail_bottom: f32) {
        let p = self.palette;
        let s = tr(self.lang);
        let expanded = nav_w >= NAV_W;

        // 1. Brand area (below integrated titlebar)
        if expanded {
            if p.ambient_waves {
                self.renderer.fill_circle(
                    28.0,
                    body_top + 22.0,
                    15.0,
                    D2D1_COLOR_F {
                        a: if p.dark { 0.14 } else { 0.10 },
                        ..p.accent_end
                    },
                );
            }
            let logo_rc = rect(16.0, body_top + 10.0, 40.0, body_top + 34.0);
            if !self.renderer.draw_bitmap_fit(BRAND_ICON_KEY, logo_rc) {
                self.renderer.fill_circle(28.0, body_top + 22.0, 7.0, p.accent);
            }
            self.renderer.draw_text(
                "TinyFlow",
                rect(48.0, body_top + 5.0, nav_w - 10.0, body_top + 25.0),
                &self.renderer.font_title,
                p.text_primary,
                false,
                false,
                true,
            );
            let ver_lbl = format!("v{}", APP_VERSION);
            if p.ambient_waves {
                let ver_w = (estimate_text_width_dip(&ver_lbl) + 12.0).clamp(46.0, nav_w - 58.0);
                let ver_rc = rect(48.0, body_top + 27.0, 48.0 + ver_w, body_top + 44.0);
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
                self.renderer.draw_text_tabular(
                    &ver_lbl,
                    rect(48.0, body_top + 26.0, nav_w - 10.0, body_top + 42.0),
                    &self.renderer.font_small,
                    p.text_tertiary,
                    false,
                    false,
                    true,
                );
            }
        } else {
            let cx = nav_w * 0.5;
            let logo_rc = rect(cx - 12.0, body_top + 12.0, cx + 12.0, body_top + 36.0);
            if !self.renderer.draw_bitmap_fit(BRAND_ICON_KEY, logo_rc) {
                self.renderer.fill_circle(cx, body_top + 24.0, 7.0, p.accent);
            }
        }

        // 2. Navigation items (4 tabs)
        let nav_items = [
            (Tab::Wallpapers, "\u{E8B9}", s.tab_wallpapers),
            (Tab::Playback, "\u{E768}", s.tab_playback),
            (Tab::Power, "\u{E945}", s.tab_power),
            (Tab::System, "\u{E713}", s.tab_system),
        ];
        let mut ny = nav_tab_item_y(body_top, Tab::Wallpapers);
        let animated_pill_y = self.current_nav_pill_y(body_top);
        for (tab, glyph, label) in nav_items {
            let item_rc = rect(SP_2, ny, nav_w - SP_2, ny + NAV_ITEM_H);
            let active = self.tab == tab;
            let hov = pt_in_rect(self.mouse_x, self.mouse_y, item_rc);
            let pressed = self.mouse_down && hov;

            if active {
                let sel_bg = if pressed {
                    p.nav_pressed
                } else if p.ambient_waves {
                    D2D1_COLOR_F {
                        a: (p.nav_hover.a * 1.6).clamp(0.08, 0.28),
                        ..p.nav_hover
                    }
                } else {
                    p.nav_hover
                };
                self.renderer.fill_round_rect(item_rc, R_CTRL, sel_bg);
                if animated_pill_y.is_none() {
                    let cy = (item_rc.top + item_rc.bottom) * 0.5;
                    let pill_rc =
                        rect(item_rc.left + 2.0, cy - 8.0, item_rc.left + 5.0, cy + 8.0);
                    if p.ambient_waves {
                        self.renderer.fill_round_rect_gradient(
                            pill_rc,
                            1.5,
                            p.accent_start,
                            p.accent_mid,
                            p.accent_end,
                        );
                    } else {
                        self.renderer.fill_round_rect(pill_rc, 1.5, p.accent);
                    }
                }
            } else if pressed {
                self.renderer.fill_round_rect(item_rc, R_CTRL, p.nav_pressed);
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
        if let Some(anim_y) = animated_pill_y {
            let cy = anim_y + NAV_ITEM_H * 0.5;
            let pill_rc = rect(SP_2 + 2.0, cy - 8.0, SP_2 + 5.0, cy + 8.0);
            if p.ambient_waves {
                self.renderer.fill_round_rect_gradient(
                    pill_rc,
                    1.5,
                    p.accent_start,
                    p.accent_mid,
                    p.accent_end,
                );
            } else {
                self.renderer.fill_round_rect(pill_rc, 1.5, p.accent);
            }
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
                    let mut label = format!("{}×{}", m.width, m.height);
                    if matches!(m.state.as_str(), "Active" | "EcoThrottled") && m.fps > 0.0 {
                        label.push_str(&format!(" · {:.0} fps", m.fps));
                    }
                    (m.state.as_str(), label)
                } else {
                    ("Idle", "—".to_string())
                };
                let dot_col = state_color(&p, st);
                if p.ambient_waves {
                    self.renderer.fill_circle(
                        cx + 5.0,
                        card_rc.top + 19.0,
                        6.0,
                        D2D1_COLOR_F { a: 0.22, ..dot_col },
                    );
                }
                self.renderer.fill_circle(cx + 5.0, card_rc.top + 19.0, 3.5, dot_col);
                self.renderer.draw_text(
                    localized_engine_state(self.lang, st),
                    rect(cx + 15.0, card_rc.top + 10.0, cr, card_rc.top + 28.0),
                    &self.renderer.font_body_semi,
                    p.text_primary,
                    false,
                    false,
                    true,
                );
                self.renderer.draw_text_tabular(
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
        let hdr_h = 40.0;
        let btn_w = primary
            .as_ref()
            .map(|(_, lbl, _, _)| {
                let label = strip_legacy_icon_prefix(lbl);
                (estimate_text_width_dip(label) * 1.08 + 48.0).clamp(108.0, 200.0)
            })
            .unwrap_or(0.0);
        let title_right = if btn_w > 0.0 {
            let right = x + w - btn_w - SP_3;
            let s = tr(self.lang);
            let layouts = [(s.opt_layout_grid, UiLayout::Grid), (s.opt_layout_list, UiLayout::List)];
            let width = measure_segmented_width(&[s.opt_layout_grid, s.opt_layout_list]);
            if right - width - x > estimate_text_width_dip(title) * 2.0 + SP_4 {
                self.draw_segmented(
                    right, y + hdr_h * 0.5, &layouts, self.config.ui_layout, Action::SetUiLayout,
                );
                right - width - SP_3
            } else {
                right
            }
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
            let by = y + (hdr_h - H_CTRL) * 0.5;
            let brc = rect(x + w - btn_w, by, x + w, by + H_CTRL);
            self.draw_button_v2(brc, Some(icon), lbl, kind, act);
        }
        y + hdr_h + SP_3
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
    (estimate_text_width_dip(label) + 24.0).clamp(64.0, 168.0)
}

fn measure_chip_flow_height(max_w: f32, chips: &[(String, bool, Action)]) -> f32 {
    if chips.is_empty() {
        return 28.0;
    }
    let mut cx = 0.0f32;
    let mut rows = 1usize;
    for (label, _, _) in chips {
        let cw = chip_width_dip(label);
        if cx > 0.0 && cx + cw > max_w {
            cx = 0.0;
            rows += 1;
        }
        cx += cw + SP_2;
    }
    rows as f32 * 28.0 + (rows.saturating_sub(1) as f32) * SP_2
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

pub(super) fn compute_content_area_for_tab(win_w: f32, nav_w: f32, tab: Tab) -> (f32, f32) {
    if tab == Tab::Wallpapers {
        let avail = (win_w - nav_w - PAGE_PAD_X * 2.0).max(260.0);
        let content_w = avail.min(WALLPAPERS_MAX_W);
        let content_x = nav_w + PAGE_PAD_X + ((avail - content_w) * 0.5).max(0.0);
        (content_x, content_w)
    } else {
        compute_content_area(win_w, nav_w)
    }
}

/// Computes `MINMAXINFO::{ptMaxPosition, ptMaxSize}` for our borderless `SETTINGS_WIN_STYLE`
/// window so maximizing fits the monitor's work area (`rcWork`) cleanly without covering the taskbar.
pub(super) fn compute_maximized_minmax_info(rc_work: RECT, rc_monitor: RECT) -> (POINT, POINT) {
    let pos = POINT {
        x: rc_work.left - rc_monitor.left,
        y: rc_work.top - rc_monitor.top,
    };
    let size = POINT {
        x: (rc_work.right - rc_work.left).max(480),
        y: (rc_work.bottom - rc_work.top).max(360),
    };
    (pos, size)
}

/// Clamps a maximized window's proposed `WM_NCCALCSIZE` rect strictly to `rc_work` so there is
/// neither off-screen overhang nor an inset border gap regardless of DWM frame inflation.
pub(super) fn clamp_maximized_client_rect(proposed: RECT, rc_work: RECT) -> RECT {
    RECT {
        left: proposed.left.max(rc_work.left),
        top: proposed.top.max(rc_work.top),
        right: proposed.right.min(rc_work.right),
        bottom: proposed.bottom.min(rc_work.bottom),
    }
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
    // Instant window-state commands (maximize/restore/minimize) must run outside `SETTINGS_APP`'s
    // `RefCell` borrow so synchronous `WM_SIZE` resizes the swapchain immediately, without blocking
    // behind the modal-dialog guard.
    if let DeferredUiTask::ShowWindowCmd { hwnd, cmd } = task {
        let _ = ShowWindow(hwnd, cmd);
        return;
    }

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
        DeferredUiTask::ShowWindowCmd { .. } => {}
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

    let min_y = H_TITLEBAR + 4.0;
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

use state::*;
use wnd_proc::settings_wnd_proc;

impl SettingsApp {
    fn slider_geom(&self, id: SliderId) -> Option<SliderGeom> {
        match id {
            SliderId::ScreensaverIdle => self.sliders.screensaver,
            SliderId::TranscodeBitrate => self.sliders.bitrate,
            SliderId::CustomColorR => self.sliders.rgb[0],
            SliderId::CustomColorG => self.sliders.rgb[1],
            SliderId::CustomColorB => self.sliders.rgb[2],
        }
    }

    fn slider_at(&self, mx: f32, my: f32) -> Option<SliderId> {
        if self
            .sliders.screensaver
            .is_some_and(|sl| pt_in_rect(mx, my, sl.hit_rect))
        {
            return Some(SliderId::ScreensaverIdle);
        }
        if self
            .sliders.bitrate
            .is_some_and(|sl| pt_in_rect(mx, my, sl.hit_rect))
        {
            return Some(SliderId::TranscodeBitrate);
        }
        for (idx, sid) in [
            SliderId::CustomColorR,
            SliderId::CustomColorG,
            SliderId::CustomColorB,
        ]
        .into_iter()
        .enumerate()
        {
            if self.sliders.rgb[idx].is_some_and(|sl| pt_in_rect(mx, my, sl.hit_rect)) {
                return Some(sid);
            }
        }
        None
    }

    fn slider_step(&self, id: SliderId) -> u32 {
        match id {
            SliderId::ScreensaverIdle => {
                (self.config.screensaver_idle_secs + SCREENSAVER_IDLE_STEP_SECS / 2)
                    / SCREENSAVER_IDLE_STEP_SECS
            }
            SliderId::TranscodeBitrate => {
                bitrate_percent_to_slider_pos(self.config.transcode_bitrate_percent)
            }
            SliderId::CustomColorR => get_rgb_channel(self.active_custom_target_rgb(), 0) as u32,
            SliderId::CustomColorG => get_rgb_channel(self.active_custom_target_rgb(), 1) as u32,
            SliderId::CustomColorB => get_rgb_channel(self.active_custom_target_rgb(), 2) as u32,
        }
    }

    fn apply_slider_step(&mut self, id: SliderId, step: u32) -> bool {
        match id {
            SliderId::ScreensaverIdle => {
                let next = step.min(SCREENSAVER_IDLE_MAX_STEPS) * SCREENSAVER_IDLE_STEP_SECS;
                if next != self.config.screensaver_idle_secs {
                    self.config.screensaver_idle_secs = next;
                    true
                } else {
                    false
                }
            }
            SliderId::TranscodeBitrate => {
                let next = slider_pos_to_bitrate_percent(step);
                if next != self.config.transcode_bitrate_percent {
                    self.config.transcode_bitrate_percent = next;
                    true
                } else {
                    false
                }
            }
            SliderId::CustomColorR | SliderId::CustomColorG | SliderId::CustomColorB => {
                let ch = match id {
                    SliderId::CustomColorR => 0,
                    SliderId::CustomColorG => 1,
                    _ => 2,
                };
                let cur_rgb = self.active_custom_target_rgb();
                let next_rgb = set_rgb_channel(cur_rgb, ch, step.min(255) as u8);
                if next_rgb != cur_rgb {
                    self.set_active_custom_target_rgb(next_rgb);
                    self.apply_theme_live();
                    true
                } else {
                    false
                }
            }
        }
    }

    fn slider_raw_value(&self, id: SliderId) -> u32 {
        match id {
            SliderId::ScreensaverIdle => self.config.screensaver_idle_secs,
            SliderId::TranscodeBitrate => self.config.transcode_bitrate_percent as u32,
            SliderId::CustomColorR => get_rgb_channel(self.active_custom_target_rgb(), 0) as u32,
            SliderId::CustomColorG => get_rgb_channel(self.active_custom_target_rgb(), 1) as u32,
            SliderId::CustomColorB => get_rgb_channel(self.active_custom_target_rgb(), 2) as u32,
        }
    }

    fn restore_slider_raw_value(&mut self, id: SliderId, val: u32) {
        match id {
            SliderId::ScreensaverIdle => self.config.screensaver_idle_secs = val,
            SliderId::TranscodeBitrate => self.config.transcode_bitrate_percent = val as u8,
            SliderId::CustomColorR | SliderId::CustomColorG | SliderId::CustomColorB => {
                let ch = match id {
                    SliderId::CustomColorR => 0,
                    SliderId::CustomColorG => 1,
                    _ => 2,
                };
                let updated = set_rgb_channel(self.active_custom_target_rgb(), ch, val.min(255) as u8);
                self.set_active_custom_target_rgb(updated);
                self.apply_theme_live();
            }
        }
    }

    fn active_custom_target_rgb(&self) -> u32 {
        match self.custom_theme.edit_target {
            CustomColorField::Accent => self.config.custom_theme.accent_rgb,
            CustomColorField::Surface => self.config.custom_theme.surface_rgb,
        }
    }

    fn set_active_custom_target_rgb(&mut self, rgb: u32) {
        match self.custom_theme.edit_target {
            CustomColorField::Accent => self.config.custom_theme.accent_rgb = rgb & 0x00FF_FFFF,
            CustomColorField::Surface => self.config.custom_theme.surface_rgb = rgb & 0x00FF_FFFF,
        }
    }
}

fn get_rgb_channel(rgb: u32, ch: usize) -> u8 {
    match ch {
        0 => ((rgb >> 16) & 0xFF) as u8,
        1 => ((rgb >> 8) & 0xFF) as u8,
        _ => (rgb & 0xFF) as u8,
    }
}

fn set_rgb_channel(rgb: u32, ch: usize, val: u8) -> u32 {
    let shift = match ch {
        0 => 16,
        1 => 8,
        _ => 0,
    };
    (rgb & 0x00FF_FFFF & !(0xFF << shift)) | ((val as u32) << shift)
}

fn bitrate_percent_to_slider_pos(pct: u8) -> u32 {
    if pct == 0 {
        BITRATE_SLIDER_AUTO
    } else {
        (pct as u32).clamp(BITRATE_SLIDER_MIN, BITRATE_SLIDER_AUTO - 1)
    }
}

fn slider_pos_to_bitrate_percent(pos: u32) -> u8 {
    if pos >= BITRATE_SLIDER_AUTO {
        0
    } else {
        pos.clamp(BITRATE_SLIDER_MIN, BITRATE_SLIDER_AUTO - 1) as u8
    }
}

fn format_transcode_bitrate_pct(pct: u8, auto_label: &str) -> String {
    if pct == 0 {
        auto_label.to_string()
    } else {
        format!("{}%", pct.clamp(10, 95))
    }
}

fn format_screensaver_delay(secs: u32, off_label: &str) -> String {
    if secs == 0 {
        off_label.to_string()
    } else if secs.is_multiple_of(30) {
        let whole = secs / 60;
        let half = if secs % 60 == 30 { 5 } else { 0 };
        format!("{whole}.{half}m")
    } else if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m{}s", secs / 60, secs % 60)
    }
}

fn nav_tab_item_y(body_top: f32, tab: Tab) -> f32 {
    let idx = match tab {
        Tab::Wallpapers => 0,
        Tab::Playback => 1,
        Tab::Power => 2,
        Tab::System => 3,
    };
    body_top + 54.0 + idx as f32 * (NAV_ITEM_H + SP_1)
}

fn classify_window_hit_test(
    x_dip: f32,
    y_dip: f32,
    w_dip: f32,
    h_dip: f32,
    zoomed: bool,
    has_modal: bool,
) -> u32 {
    if !zoomed && !has_modal {
        const BORDER: f32 = 5.0;
        const CORNER: f32 = 8.0;
        let left = x_dip < BORDER;
        let right = x_dip >= w_dip - BORDER;
        let top = y_dip < BORDER;
        let bottom = y_dip >= h_dip - BORDER;

        if y_dip < CORNER && x_dip < CORNER {
            return HTTOPLEFT;
        }
        if y_dip < CORNER && x_dip >= w_dip - CORNER {
            return HTTOPRIGHT;
        }
        if y_dip >= h_dip - CORNER && x_dip < CORNER {
            return HTBOTTOMLEFT;
        }
        if y_dip >= h_dip - CORNER && x_dip >= w_dip - CORNER {
            return HTBOTTOMRIGHT;
        }
        if top {
            return HTTOP;
        }
        if bottom {
            return HTBOTTOM;
        }
        if left {
            return HTLEFT;
        }
        if right {
            return HTRIGHT;
        }
    }

    if (0.0..H_TITLEBAR).contains(&y_dip) {
        if x_dip >= w_dip - CAPTION_BTN_W * 3.0 {
            return HTCLIENT;
        }
        if !has_modal {
            return HTCAPTION;
        }
    }

    HTCLIENT
}

fn format_diagnostics_report(
    config: &AppConfig,
    telemetry: Option<&DaemonTelemetry>,
    dpi: f32,
) -> String {
    let dpi_pct = ((dpi / 96.0) * 100.0).round() as u32;
    let mut out = String::new();
    out.push_str(&format!("TinyFlow v{}\n", APP_VERSION));
    let theme_desc = if config.ui_theme == UiThemeStyle::Custom {
        format!(
            "custom({}/{}/{})",
            format_hex_rgb(config.custom_theme.accent_rgb),
            format_hex_rgb(config.custom_theme.surface_rgb),
            config.custom_theme.mode.as_str()
        )
    } else {
        config.ui_theme.as_str().to_string()
    };
    out.push_str(&format!(
        "UI Theme: {} | Layout: {:?} | DPI Scale: {}%\n",
        theme_desc,
        config.ui_layout,
        dpi_pct
    ));
    out.push_str(&format!(
        "Config: scale={:?}, fps_cap={}, speed={}%, dim={}%, screensaver={}s\n",
        config.scale_mode,
        config.fps_cap,
        config.speed_percent,
        config.dim_percent,
        config.screensaver_idle_secs
    ));
    out.push_str(&format!(
        "Eco: occlusion={:?}, hibernate={}s, fullscreen_hib={}, prefer_igpu={}, eco_qos={}, library_items={}\n",
        config.occlusion_mode,
        config.hibernate_delay_secs,
        config.hibernate_on_fullscreen,
        config.prefer_igpu,
        config.eco_qos,
        config.library.len()
    ));
    if let Some(t) = telemetry {
        out.push_str(&format!(
            "Engine: GPU={}, Topology={}, RAM={:.1}MB, VRAM={:.1}MB, OnBattery={}, BatterySaver={}\n",
            short_gpu_name(&t.adapter_name),
            t.topology,
            t.working_set_mb,
            t.vram_mb,
            t.on_battery,
            t.battery_saver
        ));
        if let Some(ref m) = t.primary {
            out.push_str(&format!(
                "Display: {}x{}, State={}, RenderPath={}, HwDecode={}, FPS={:.1}, Source={}x{}\n",
                m.width,
                m.height,
                m.state,
                m.render_path,
                m.hw_decode,
                m.fps,
                m.video_w,
                m.video_h
            ));
        }
    } else {
        out.push_str("Engine: Offline\n");
    }
    out
}

fn append_diagnostics_extras(
    out: &mut String,
    flight_report: Option<&str>,
    last_crash: Option<&str>,
) {
    if let Some(flight) = flight_report {
        let trimmed = flight.trim();
        if !trimmed.is_empty() {
            out.push_str("--- Flight Recorder ---\n");
            out.push_str(trimmed);
            out.push('\n');
        }
    }
    if let Some(crash) = last_crash {
        let trimmed = crash.trim();
        if !trimmed.is_empty() {
            out.push_str("--- Last Crash Summary ---\n");
            out.push_str(trimmed);
            out.push('\n');
        }
    }
}

fn compute_slider_frac_from_x(mouse_x: f32, track_left: f32, track_right: f32) -> f32 {
    let width = (track_right - track_left).max(1.0);
    ((mouse_x - track_left) / width).clamp(0.0, 1.0)
}

fn compute_slider_value_from_x(
    mouse_x: f32,
    track_left: f32,
    track_right: f32,
    min: u32,
    max: u32,
) -> u32 {
    if max <= min {
        return min;
    }
    let frac = compute_slider_frac_from_x(mouse_x, track_left, track_right);
    min + (frac * (max - min) as f32).round() as u32
}

/// Quantizes continuous `frac` (`0.0..=1.0`) to an integer step with ±12% boundary hysteresis
/// so slight hand tremor near a step edge never flickers the displayed value back and forth.
fn compute_slider_step_with_hysteresis(
    frac: f32,
    min: u32,
    max: u32,
    current_step: u32,
) -> u32 {
    if max <= min {
        return min;
    }
    let f = frac.clamp(0.0, 1.0);
    if f <= 0.002 {
        return min;
    }
    if f >= 0.998 {
        return max;
    }
    let pos = min as f32 + f * (max - min) as f32;
    let cur = current_step.clamp(min, max);
    if (pos - cur as f32).abs() < 0.62 {
        cur
    } else {
        pos.round().clamp(min as f32, max as f32) as u32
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
/// and whether horizontal or vertical cropping is active for the Cover framing visual preview.
fn compute_cover_preview_rects(
    slot_rc: D2D_RECT_F,
    vid_ar: f32,
    mon_ar: f32,
    cover_offset_x: u8,
    cover_offset_y: u8,
) -> (D2D_RECT_F, D2D_RECT_F, bool, bool) {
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
        (vid_rc, rect(cl, vt, cl + crop_w, vt + vh), true, false)
    } else if mon_ar > vid_ar + 0.005 {
        let crop_h = (vh * (vid_ar / mon_ar)).clamp(16.0, vh);
        let extra = (vh - crop_h).max(0.0);
        let frac = cover_offset_y.min(100) as f32 / 100.0;
        let ct = vt + extra * frac;
        (vid_rc, rect(vl, ct, vl + vw, ct + crop_h), false, true)
    } else {
        (vid_rc, vid_rc, false, false)
    }
}

/// Maps pointer X while dragging inside the Cover visual preview box into `0..=100` horizontal offset.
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

/// Maps pointer Y while dragging inside a portrait/tall Cover preview box into `0..=100` vertical offset.
fn compute_cover_offset_y_from_drag(
    mouse_y: f32,
    vid_rc: D2D_RECT_F,
    crop_rc: D2D_RECT_F,
    grab_y: f32,
) -> u8 {
    let vh = (vid_rc.bottom - vid_rc.top).max(1.0);
    let ch = (crop_rc.bottom - crop_rc.top).clamp(1.0, vh);
    let travel = (vh - ch).max(1.0);
    let desired_top = mouse_y - grab_y;
    let frac = ((desired_top - vid_rc.top) / travel).clamp(0.0, 1.0);
    (frac * 100.0).round() as u8
}

fn reorder_wallpaper(config: &mut AppConfig, from: usize, to: usize, path: &str) -> bool {
    let families = config.wallpaper_families();
    // A background import may change the source index during the drag.
    let Some(moved) = families.get(from).filter(|family| family.contains_path(path)) else {
        return false;
    };
    if !crate::player::transcode::reorder_library_family(&mut config.library, &families, from, to) {
        return false;
    }

    let Some(group) = config.groups.iter_mut().find(|g| g.name == config.active_group) else {
        return true;
    };
    let Some(member) = group.videos.iter().position(|video| moved.contains_path(video)) else {
        return true;
    };
    // Move only this member past the last group entry crossed. Preserve custom check-in order
    // when it already lies on the intended side of that entry.
    let forward = from < to;
    let anchor = if forward {
        families[from + 1..=to].iter().rev().find_map(|family| {
            group.videos.iter().rposition(|video| family.contains_path(video))
        })
    } else {
        families[to..from].iter().find_map(|family| {
            group.videos.iter().position(|video| family.contains_path(video))
        })
    };
    if let Some(target) = anchor.filter(|&target| (member < target) == forward) {
        let video = group.videos.remove(member);
        group.videos.insert(target, video);
    }
    true
}

fn in_library_viewport(
    items: &[LibraryItemGeom],
    (top, bottom): (f32, f32),
    x: f32,
    y: f32,
) -> bool {
    // Each visible row starts at the left edge. Gaps between columns are valid drop targets.
    y >= top && y < bottom
        && items.first().is_some_and(|item| x >= item.rect.left)
        && items.iter().any(|item| x <= item.rect.right)
}

fn compute_drag_target_index(
    items: &[LibraryItemGeom],
    body_bounds: (f32, f32),
    mx: f32,
    my: f32,
) -> Option<usize> {
    if !in_library_viewport(items, body_bounds, mx, my) {
        return None;
    }
    for it in items {
        if pt_in_rect(mx, my, it.rect) {
            return Some(it.index);
        }
    }
    let mut best_idx = None;
    let mut best_dist = f32::MAX;
    for it in items {
        let cx = (it.rect.left + it.rect.right) * 0.5;
        let cy = (it.rect.top + it.rect.bottom) * 0.5;
        let dx = mx - cx;
        let dy = my - cy;
        let d2 = dx * dx + dy * dy;
        if d2 < best_dist {
            best_dist = d2;
            best_idx = Some(it.index);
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

        // Maximized 1920 DIP window expands Wallpapers gallery up to WALLPAPERS_MAX_W
        // while keeping settings tabs centered at CONTENT_MAX_W.
        let (wx, ww) = compute_content_area_for_tab(1920.0, NAV_W, Tab::Wallpapers);
        assert_eq!(ww, WALLPAPERS_MAX_W);
        assert!((wx - (NAV_W + PAGE_PAD_X + (1920.0 - NAV_W - PAGE_PAD_X * 2.0 - WALLPAPERS_MAX_W) * 0.5)).abs() < 0.01);
        let (px, pw) = compute_content_area_for_tab(1920.0, NAV_W, Tab::Playback);
        assert_eq!(pw, CONTENT_MAX_W);
        assert!(px > wx);
    }

    #[test]
    fn maximized_minmax_and_client_rect_respect_work_area_across_monitors() {
        // Primary 2560x1440 monitor with 48px bottom taskbar
        let mon = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let work = RECT { left: 0, top: 0, right: 2560, bottom: 1392 };
        let (pos, size) = compute_maximized_minmax_info(work, mon);
        assert_eq!((pos.x, pos.y), (0, 0));
        assert_eq!((size.x, size.y), (2560, 1392));

        // Secondary monitor to the left with top taskbar
        let mon2 = RECT { left: -1920, top: 0, right: 0, bottom: 1080 };
        let work2 = RECT { left: -1920, top: 40, right: 0, bottom: 1080 };
        let (pos2, size2) = compute_maximized_minmax_info(work2, mon2);
        assert_eq!((pos2.x, pos2.y), (0, 40));
        assert_eq!((size2.x, size2.y), (1920, 1040));

        // WM_NCCALCSIZE clamp yields exact rcWork whether Windows passes rcWork directly
        // or inflates it by +-8px resize frame overhang.
        let exact = clamp_maximized_client_rect(work, work);
        assert_eq!((exact.left, exact.top, exact.right, exact.bottom), (0, 0, 2560, 1392));
        let inflated = RECT { left: -8, top: -8, right: 2568, bottom: 1400 };
        let clamped = clamp_maximized_client_rect(inflated, work);
        assert_eq!((clamped.left, clamped.top, clamped.right, clamped.bottom), (0, 0, 2560, 1392));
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
        for style in [
            UiThemeStyle::Warm,
            UiThemeStyle::Ocean,
            UiThemeStyle::Win11,
            UiThemeStyle::Custom,
        ] {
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
                    UiThemeStyle::Custom => {
                        ThemePalette::custom_palette(dark, 0x10B981, 0x0F172A)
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
    fn dragging_a_variant_moves_its_family_without_sorting_the_whole_group() {
        let mut config = AppConfig {
            library: vec![
                "a.mp4".into(), "a_1080p.mp4".into(), "b.mp4".into(), "c.mp4".into(), "d.mp4".into(),
            ],
            ..AppConfig::default()
        };
        config.create_group("Playlist");
        for path in ["d.mp4", "a.mp4", "c.mp4"] {
            config.toggle_video_in_active_group(path);
        }
        assert!(reorder_wallpaper(&mut config, 0, 2, "a_1080p.mp4"));
        assert_eq!(config.library, ["b.mp4", "c.mp4", "a.mp4", "a_1080p.mp4", "d.mp4"]);
        assert_eq!(config.active_group_ref().unwrap().videos, ["d.mp4", "c.mp4", "a.mp4"]);

        // An ungrouped item and already-correct relative order must not disturb the playlist.
        assert!(reorder_wallpaper(&mut config, 0, 1, "b.mp4"));
        assert!(reorder_wallpaper(&mut config, 2, 3, "a.mp4"));
        assert_eq!(config.active_group_ref().unwrap().videos, ["d.mp4", "c.mp4", "a.mp4"]);
        assert!(reorder_wallpaper(&mut config, 3, 0, "a.mp4"));
        assert_eq!(config.active_group_ref().unwrap().videos, ["d.mp4", "a.mp4", "c.mp4"]);
        assert!(!reorder_wallpaper(&mut config, 0, 2, "c.mp4"));
        assert!(!reorder_wallpaper(&mut config, 1, 1, "c.mp4"));
        assert!(!reorder_wallpaper(&mut config, 9, 0, "c.mp4"));
    }

    #[test]
    fn wallpaper_drag_accepts_grid_gaps_and_cancels_outside_the_viewport() {
        let grid = vec![
            LibraryItemGeom { index: 0, path: "a".into(), rect: rect(10.0, 100.0, 190.0, 200.0) },
            LibraryItemGeom { index: 1, path: "b".into(), rect: rect(200.0, 100.0, 380.0, 200.0) },
            LibraryItemGeom { index: 2, path: "c".into(), rect: rect(10.0, 210.0, 190.0, 310.0) },
            LibraryItemGeom { index: 3, path: "d".into(), rect: rect(200.0, 210.0, 380.0, 310.0) },
        ];
        let target = |x, y| compute_drag_target_index(&grid, (120.0, 290.0), x, y);
        assert_eq!(target(250.0, 150.0), Some(1));
        assert_eq!(target(50.0, 260.0), Some(2));
        assert_eq!(target(100.0, 206.0), Some(2));
        assert_eq!(target(196.0, 270.0), Some(3));
        assert_eq!(target(9.0, 150.0), None);
        assert_eq!(target(381.0, 150.0), None);
        assert_eq!(target(250.0, 119.0), None);
        assert_eq!(target(250.0, 290.0), None);
        assert_eq!(target(-1.0, -1.0), None);
    }

    #[test]
    fn cover_preview_box_tracks_left_center_right_and_drag_mapping() {
        let slot = rect(400.0, 100.0, 620.0, 188.0);
        // 21:9 ultrawide video on 16:9 screen -> horizontal crop active
        let (vid_l, crop_l, horiz, vert) =
            compute_cover_preview_rects(slot, 21.0 / 9.0, 16.0 / 9.0, 0, 50);
        assert!(horiz && !vert);
        assert!((crop_l.left - vid_l.left).abs() < 0.01);
        assert!(crop_l.right < vid_l.right - 10.0);

        let (vid_c, crop_c, _, _) =
            compute_cover_preview_rects(slot, 21.0 / 9.0, 16.0 / 9.0, 50, 50);
        let left_margin = crop_c.left - vid_c.left;
        let right_margin = vid_c.right - crop_c.right;
        assert!((left_margin - right_margin).abs() < 0.1);

        let (vid_r, crop_r, _, _) =
            compute_cover_preview_rects(slot, 21.0 / 9.0, 16.0 / 9.0, 100, 50);
        assert!((crop_r.right - vid_r.right).abs() < 0.01);

        // Portrait 9:16 video on 16:9 screen -> vertical crop active (top=0, bottom=100)
        let (pv_t, pc_t, ph, pv) = compute_cover_preview_rects(slot, 9.0 / 16.0, 16.0 / 9.0, 50, 0);
        assert!(!ph && pv);
        assert!((pc_t.top - pv_t.top).abs() < 0.01);
        let (pv_b, pc_b, _, _) = compute_cover_preview_rects(slot, 9.0 / 16.0, 16.0 / 9.0, 50, 100);
        assert!((pc_b.bottom - pv_b.bottom).abs() < 0.01);
        let ch = pc_t.bottom - pc_t.top;
        assert_eq!(compute_cover_offset_y_from_drag(pv_t.top, pv_t, pc_t, ch * 0.5), 0);
        assert_eq!(compute_cover_offset_y_from_drag(pv_b.bottom, pv_b, pc_b, ch * 0.5), 100);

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

    #[test]
    fn slider_value_mapping_clamps_and_rounds_across_0_to_30_mins_half_min_steps() {
        let left = 200.0;
        let right = 440.0;
        assert_eq!(compute_slider_value_from_x(100.0, left, right, 0, 60), 0);
        assert_eq!(compute_slider_value_from_x(200.0, left, right, 0, 60), 0);
        assert_eq!(compute_slider_value_from_x(320.0, left, right, 0, 60), 30);
        assert_eq!(compute_slider_value_from_x(440.0, left, right, 0, 60), 60);
        assert_eq!(compute_slider_value_from_x(600.0, left, right, 0, 60), 60);
        // 1/60th along the track maps cleanly to 1 step (= 30s)
        let half_min_x = left + (right - left) / 60.0;
        assert_eq!(compute_slider_value_from_x(half_min_x, left, right, 0, 60), 1);

        assert_eq!(format_screensaver_delay(0, "Off"), "Off");
        assert_eq!(format_screensaver_delay(30, "Off"), "0.5m");
        assert_eq!(format_screensaver_delay(60, "Off"), "1.0m");
        assert_eq!(format_screensaver_delay(90, "Off"), "1.5m");
        assert_eq!(format_screensaver_delay(1800, "Off"), "30.0m");

        // Boundary hysteresis prevents single-pixel hand tremor from oscillating across half-minute edges
        let step_10 = compute_slider_step_with_hysteresis(10.55 / 60.0, 0, 60, 10);
        assert_eq!(step_10, 10);
        let step_11 = compute_slider_step_with_hysteresis(10.65 / 60.0, 0, 60, 10);
        assert_eq!(step_11, 11);
        // Endpoints always snap cleanly to 0 and 60
        assert_eq!(compute_slider_step_with_hysteresis(0.0, 0, 60, 1), 0);
        assert_eq!(compute_slider_step_with_hysteresis(1.0, 0, 60, 59), 60);

        // Stepless bitrate ratio slider maps 10%..=95% and rightmost Auto (0) cleanly
        assert_eq!(bitrate_percent_to_slider_pos(0), BITRATE_SLIDER_AUTO);
        assert_eq!(bitrate_percent_to_slider_pos(10), 10);
        assert_eq!(bitrate_percent_to_slider_pos(63), 63);
        assert_eq!(bitrate_percent_to_slider_pos(95), 95);
        assert_eq!(slider_pos_to_bitrate_percent(BITRATE_SLIDER_AUTO), 0);
        assert_eq!(slider_pos_to_bitrate_percent(42), 42);
        assert_eq!(slider_pos_to_bitrate_percent(10), 10);
        assert_eq!(format_transcode_bitrate_pct(0, "Auto"), "Auto");
        assert_eq!(format_transcode_bitrate_pct(42, "Auto"), "42%");
    }

    #[test]
    fn window_hit_test_classifies_resize_edges_caption_and_buttons() {
        let w = 820.0;
        let h = 580.0;
        // Restored window: corners & edges map to resize HT_* codes
        assert_eq!(classify_window_hit_test(2.0, 2.0, w, h, false, false), HTTOPLEFT);
        assert_eq!(classify_window_hit_test(w - 2.0, 2.0, w, h, false, false), HTTOPRIGHT);
        assert_eq!(classify_window_hit_test(2.0, h - 2.0, w, h, false, false), HTBOTTOMLEFT);
        assert_eq!(classify_window_hit_test(w - 2.0, h - 2.0, w, h, false, false), HTBOTTOMRIGHT);
        assert_eq!(classify_window_hit_test(200.0, 2.0, w, h, false, false), HTTOP);
        assert_eq!(classify_window_hit_test(2.0, 200.0, w, h, false, false), HTLEFT);
        assert_eq!(classify_window_hit_test(w - 2.0, 200.0, w, h, false, false), HTRIGHT);
        assert_eq!(classify_window_hit_test(200.0, h - 2.0, w, h, false, false), HTBOTTOM);

        // Titlebar drag area vs right-aligned caption buttons
        assert_eq!(classify_window_hit_test(140.0, 16.0, w, h, false, false), HTCAPTION);
        assert_eq!(
            classify_window_hit_test(w - CAPTION_BTN_W * 1.5, 16.0, w, h, false, false),
            HTCLIENT
        );
        // Body client area
        assert_eq!(classify_window_hit_test(300.0, 140.0, w, h, false, false), HTCLIENT);

        // Maximized window suppresses resize borders and keeps caption/buttons active
        assert_eq!(classify_window_hit_test(2.0, 2.0, w, h, true, false), HTCAPTION);
        assert_eq!(classify_window_hit_test(2.0, 200.0, w, h, true, false), HTCLIENT);
        // Modal/menu suppresses HTCAPTION drag
        assert_eq!(classify_window_hit_test(140.0, 16.0, w, h, false, true), HTCLIENT);
    }

    #[test]
    fn diagnostics_report_formats_telemetry_and_omits_user_paths() {
        let mut cfg = AppConfig {
            video_path: r"D:\secret_user_folder\my_wallpaper.mp4".to_string(),
            ..Default::default()
        };
        cfg.library.push(cfg.video_path.clone());
        let tele = DaemonTelemetry {
            adapter_name: "NVIDIA GeForce RTX 4060".to_string(),
            topology: "Win11 24H2 RaisedDesktop".to_string(),
            working_set_mb: 18.4,
            vram_mb: 42.0,
            on_battery: false,
            battery_saver: false,
            primary: Some(crate::ipc::MonitorStatusSnapshot {
                device_name: "DISPLAY1".to_string(),
                width: 2560,
                height: 1440,
                state: "Active".to_string(),
                render_path: "MPO Native NV12".to_string(),
                hw_decode: true,
                fps: 60.0,
                video_path: cfg.video_path.clone(),
                video_w: 2560,
                video_h: 1440,
            }),
            ..Default::default()
        };

        let out = format_diagnostics_report(&cfg, Some(&tele), 144.0);
        assert!(out.contains("TinyFlow v"));
        assert!(out.contains("NVIDIA GeForce RTX 4060"));
        assert!(out.contains("MPO Native NV12"));
        assert!(out.contains("DPI Scale: 150%"));
        assert!(!out.contains("secret_user_folder"));
        assert!(!out.contains("my_wallpaper.mp4"));
    }

    #[test]
    fn rgb_channel_helpers_extract_and_replace_bytes_cleanly() {
        let mut rgb = 0x8AB4F8u32;
        assert_eq!(get_rgb_channel(rgb, 0), 0x8A);
        assert_eq!(get_rgb_channel(rgb, 1), 0xB4);
        assert_eq!(get_rgb_channel(rgb, 2), 0xF8);

        rgb = set_rgb_channel(rgb, 0, 0x10);
        rgb = set_rgb_channel(rgb, 1, 0xB9);
        rgb = set_rgb_channel(rgb, 2, 0x81);
        assert_eq!(rgb, 0x10B981);
    }
}
