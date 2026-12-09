pub mod renderer;
pub mod theme;
pub mod thumbnails;

use std::cell::RefCell;
use std::path::Path;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromPoint, MONITORINFO,
    MONITOR_DEFAULTTOPRIMARY, PAINTSTRUCT,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DispatchMessageW, FindWindowW, GetClientRect,
    GetMessageW, KillTimer, LoadCursorW, PostQuitMessage, RegisterClassExW, SendMessageW,
    SetCursor, SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, TranslateMessage, HICON,
    ICON_BIG, ICON_SMALL, IDC_ARROW, IDC_HAND, MINMAXINFO, MSG, SWP_NOACTIVATE, SWP_NOZORDER,
    SW_RESTORE, SW_SHOW, WM_DESTROY, WM_DPICHANGED, WM_DROPFILES, WM_ERASEBKGND,
    WM_GETMINMAXINFO, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_SETTINGCHANGE,
    WM_SETICON, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_EX_ACCEPTFILES, WS_EX_NOREDIRECTIONBITMAP,
    WS_OVERLAPPEDWINDOW,
};

use crate::config::{
    is_supported_video_file, set_autostart_enabled, AppConfig, BatteryPolicy, OcclusionMode,
    ScaleMode,
};
use crate::icon::create_app_icon;
use crate::install::{
    detect_install_status, install_self, open_install_folder, open_releases_page, uninstall_self,
    InstallStatus, APP_VERSION,
};
use crate::ipc::{self, DaemonTelemetry};
use crate::tray::pick_video_file;
use renderer::D2DRenderer;
use theme::{apply_win11_mica, rgba, ThemePalette};
use thumbnails::{ThumbnailLoader, WM_THUMBNAIL_READY};

const SETTINGS_CLASS: PCWSTR = w!("TinyFlowSettingsWindow");
const TIMER_TELEMETRY_POLL: usize = 101;
const DEFAULT_W_DIP: i32 = 760;
const DEFAULT_H_DIP: i32 = 520;
const MIN_W_DIP: i32 = 640;
const MIN_H_DIP: i32 = 440;
const HEADER_H: f32 = 46.0;
const STATUS_BAR_H: f32 = 28.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Wallpapers,
    EcoPlayback,
    SystemDiag,
}

#[derive(Debug, Clone)]
enum Action {
    SelectTab(Tab),
    SelectMonitor(usize),
    ImportVideo,
    ApplyVideo(String),
    RemoveLibraryVideo(String),
    ToggleSameOnAll,
    SetOcclusionMode(OcclusionMode),
    ToggleHibernateFullscreen,
    SetHibernateDelay(u32),
    SetBatteryPolicy(BatteryPolicy),
    TogglePauseBatterySaver,
    TogglePreferIgpu,
    ToggleEcoQos,
    SetScaleMode(ScaleMode),
    SetFpsCap(u32),
    ToggleAutostart,
    ToggleManualPause,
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
    icon: Option<HICON>,
    toast: Option<String>,
    confirm_uninstall: bool,
}

thread_local! {
    static SETTINGS_APP: RefCell<Option<SettingsApp>> = const { RefCell::new(None) };
}

/// Entry point for the isolated `tinyflow.exe --settings` process.
/// Closing the window terminates the process so Windows reclaims 100% of UI memory.
pub fn run_settings_window() {
    unsafe {
        if let Ok(existing) = FindWindowW(SETTINGS_CLASS, None) {
            if !existing.0.is_null() {
                let _ = ShowWindow(existing, SW_RESTORE);
                let _ = SetForegroundWindow(existing);
                return;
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

        // Size exact DPI-scaled client area (760x520 DIP) and center on primary monitor before showing.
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

        let icon = create_app_icon();
        if let Some(ic) = icon {
            SendMessageW(
                hwnd,
                WM_SETICON,
                WPARAM(ICON_BIG as usize),
                LPARAM(ic.0 as isize),
            );
            SendMessageW(
                hwnd,
                WM_SETICON,
                WPARAM(ICON_SMALL as usize),
                LPARAM(ic.0 as isize),
            );
        }

        DragAcceptFiles(hwnd, true);

        let palette = ThemePalette::from_system();
        apply_win11_mica(hwnd, palette.dark);

        let mut cr = RECT::default();
        let _ = GetClientRect(hwnd, &mut cr);
        let dpi = GetDpiForWindow(hwnd).max(96) as f32;

        let Ok(renderer) = D2DRenderer::new(
            hwnd,
            (cr.right - cr.left).max(64) as u32,
            (cr.bottom - cr.top).max(64) as u32,
            dpi,
        ) else {
            CoUninitialize();
            return;
        };

        let config = AppConfig::load();
        let mut thumbs = ThumbnailLoader::new(hwnd);
        for path in &config.library {
            thumbs.request(path);
        }
        let telemetry = ipc::query_telemetry();
        let install_status = detect_install_status();

        let mut app = SettingsApp {
            hwnd,
            renderer,
            palette,
            config,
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
            icon,
            toast: None,
            confirm_uninstall: false,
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
                if let Some(ic) = app.icon {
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

    let px_w = desired_w.min((work_w - 32).max(640));
    let px_h = desired_h.min((work_h - 32).max(440));
    let x = work_l + (work_w - px_w) / 2;
    let y = work_t + (work_h - px_h) / 2;
    (x, y, px_w, px_h)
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
            self.toast = Some("已保存配置（后台未运行）".to_string());
        }
        self.telemetry = ipc::query_telemetry();
        self.request_repaint();
    }

    fn import_paths(&mut self, paths: Vec<String>) {
        let mut imported_first = None;
        for p in paths {
            if is_supported_video_file(Path::new(&p)) {
                self.config.add_to_library(&p);
                self.thumbs.request(&p);
                if imported_first.is_none() {
                    imported_first = Some(p);
                }
            }
        }
        if let Some(first) = imported_first {
            self.apply_video_to_target(first);
        } else {
            self.toast = Some("仅支持 MP4 / MOV / MKV / WMV / WebM".to_string());
            self.request_repaint();
        }
    }

    fn apply_video_to_target(&mut self, path: String) {
        self.config.add_to_library(&path);
        self.thumbs.request(&path);
        self.config.manual_paused = false;

        if self.config.same_on_all_monitors {
            self.config.video_path = path;
        } else if let Some(dev) = self.selected_monitor_device() {
            self.config.set_monitor_video(&dev, path.clone());
            if self.config.video_path.is_empty() {
                self.config.video_path = path;
            }
        } else {
            self.config.video_path = path;
        }
        self.save_and_reload("已切换壁纸并热更新");
    }

    fn selected_monitor_device(&self) -> Option<String> {
        let tele = self.telemetry.as_ref()?;
        tele.monitors
            .get(self.selected_monitor)
            .or_else(|| tele.monitors.first())
            .map(|m| m.device_name.clone())
    }

    fn active_video_for_selected(&self) -> &str {
        if let Some(dev) = self.selected_monitor_device() {
            self.config.video_for_monitor(&dev)
        } else {
            &self.config.video_path
        }
    }

    fn handle_click(&mut self) {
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
            return;
        };

        if !matches!(action, Action::UninstallApp) {
            self.confirm_uninstall = false;
        }

        match action {
            Action::SelectTab(tab) => {
                if self.tab != tab {
                    self.tab = tab;
                    self.scroll_y = 0.0;
                    self.toast = None;
                    self.request_repaint();
                }
            }
            Action::SelectMonitor(idx) => {
                self.selected_monitor = idx;
                self.request_repaint();
            }
            Action::ImportVideo => {
                if let Some(path) = pick_video_file(self.hwnd) {
                    self.apply_video_to_target(path);
                }
            }
            Action::ApplyVideo(path) => self.apply_video_to_target(path),
            Action::RemoveLibraryVideo(path) => {
                self.config.remove_from_library(&path);
                self.save_and_reload("已移除壁纸");
            }
            Action::ToggleSameOnAll => {
                self.config.same_on_all_monitors = !self.config.same_on_all_monitors;
                self.save_and_reload("已更新多屏策略");
            }
            Action::SetOcclusionMode(m) => {
                self.config.occlusion_mode = m;
                self.save_and_reload("已更新遮挡检测");
            }
            Action::ToggleHibernateFullscreen => {
                self.config.hibernate_on_fullscreen = !self.config.hibernate_on_fullscreen;
                self.save_and_reload("已更新全屏显存回收");
            }
            Action::SetHibernateDelay(secs) => {
                self.config.hibernate_delay_secs = secs;
                self.save_and_reload("已更新休眠延迟");
            }
            Action::SetBatteryPolicy(p) => {
                self.config.battery_policy = p;
                self.save_and_reload("已更新电池策略");
            }
            Action::TogglePauseBatterySaver => {
                self.config.pause_on_battery_saver = !self.config.pause_on_battery_saver;
                self.save_and_reload("已更新节电联动");
            }
            Action::TogglePreferIgpu => {
                self.config.prefer_igpu = !self.config.prefer_igpu;
                self.save_and_reload("已切换核显偏好");
            }
            Action::ToggleEcoQos => {
                self.config.eco_qos = !self.config.eco_qos;
                self.save_and_reload("已更新 EcoQoS 调度");
            }
            Action::SetScaleMode(m) => {
                self.config.scale_mode = m;
                self.save_and_reload("已更新画面填充");
            }
            Action::SetFpsCap(fps) => {
                self.config.fps_cap = fps;
                self.save_and_reload("已更新帧率上限");
            }
            Action::ToggleAutostart => {
                let target = !self.config.autostart;
                if set_autostart_enabled(target) {
                    self.config.autostart = target;
                    self.save_and_reload(if target {
                        "已开启开机自启"
                    } else {
                        "已关闭开机自启"
                    });
                }
            }
            Action::ToggleManualPause => {
                self.config.manual_paused = !self.config.manual_paused;
                self.save_and_reload(if self.config.manual_paused {
                    "已暂停壁纸"
                } else {
                    "已恢复播放"
                });
            }
            Action::InstallToMachine => {
                let relaunch = self.telemetry.is_some();
                match install_self(self.config.autostart, relaunch) {
                    Ok(_) => {
                        self.install_status = detect_install_status();
                        self.config.dismiss_install_banner = true;
                        let _ = self.config.save();
                        self.telemetry = ipc::query_telemetry();
                        self.toast = Some("已安装到本机并创建开始菜单图标".to_string());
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
                self.toast = Some("已重建桌面挂载层".to_string());
                self.request_repaint();
            }
            Action::TrimVram => {
                let _ = ipc::send_command("TRIM");
                self.telemetry = ipc::query_telemetry();
                self.toast = Some("已回收显存与工作集".to_string());
                self.request_repaint();
            }
            Action::UninstallApp => {
                if !self.confirm_uninstall {
                    self.confirm_uninstall = true;
                    self.toast = Some("再次点击「确认卸载」将清理程序与快捷方式".to_string());
                    self.request_repaint();
                } else {
                    let _ = uninstall_self(false, true);
                    unsafe {
                        PostQuitMessage(0);
                    }
                }
            }
            Action::QuitDaemon => {
                let _ = ipc::send_command("QUIT");
                unsafe {
                    PostQuitMessage(0);
                }
            }
        }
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

        self.draw_header(w);
        self.renderer
            .draw_line(0.0, HEADER_H, w, HEADER_H, self.palette.divider, 1.0);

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

        // Left: compact brand mark + version pill
        self.renderer
            .fill_circle(24.0, HEADER_H * 0.5, 5.5, p.accent);
        self.renderer.draw_text(
            "TinyFlow",
            rect(35.0, 0.0, 118.0, HEADER_H),
            &self.renderer.font_title,
            p.text_primary,
            false,
            false,
            true,
        );
        let ver_rc = rect(112.0, 15.0, 154.0, 31.0);
        self.renderer.fill_round_rect(ver_rc, 5.0, p.control_bg);
        self.renderer.draw_text(
            &format!("v{}", APP_VERSION),
            ver_rc,
            &self.renderer.font_caption,
            p.text_secondary,
            true,
            false,
            true,
        );

        // Center: compact 3-tab Fluent pill switcher
        let tabs = [
            (Tab::Wallpapers, "壁纸"),
            (Tab::EcoPlayback, "播放与节能"),
            (Tab::SystemDiag, "系统与诊断"),
        ];
        let tab_w = 96.0;
        let rail_w = tab_w * 3.0 + 6.0;
        let rail_x = ((w - rail_w) * 0.5).max(164.0);
        let rail_rc = rect(rail_x, 8.0, rail_x + rail_w, HEADER_H - 8.0);
        self.renderer.fill_round_rect(rail_rc, 8.0, p.control_bg);
        self.renderer
            .stroke_round_rect(rail_rc, 8.0, p.card_border, 1.0);

        for (i, (tab, label)) in tabs.iter().enumerate() {
            let tx = rail_x + 3.0 + i as f32 * tab_w;
            let trc = rect(tx, 10.5, tx + tab_w, HEADER_H - 10.5);
            let active = self.tab == *tab;
            let hov = pt_in_rect(self.mouse_x, self.mouse_y, trc);

            if active {
                self.renderer.fill_round_rect(trc, 6.0, p.accent);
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

        // Right: compact Pause/Resume + Quit daemon buttons
        let quit_rc = rect(w - 64.0, 10.0, w - 16.0, HEADER_H - 10.0);
        let pause_rc = rect(w - 134.0, 10.0, w - 70.0, HEADER_H - 10.0);
        let pause_lbl = if self.config.manual_paused {
            "▶ 恢复"
        } else {
            "⏸ 暂停"
        };
        self.draw_button(pause_rc, pause_lbl, false, Action::ToggleManualPause);

        let quit_hov = pt_in_rect(self.mouse_x, self.mouse_y, quit_rc);
        if quit_hov {
            self.renderer
                .fill_round_rect(quit_rc, 6.0, rgba(248, 113, 113, 0.16));
        }
        self.renderer.draw_text(
            "退出",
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
                "当前在下载/临时目录运行 · 建议一键安装到本机固定路径并创建开始菜单图标"
            } else {
                "当前为绿色便携模式 · 可一键安装到本机（开始菜单 + 系统卸载列表，免管理员权限）"
            };
            self.renderer.draw_text(
                tip,
                rect(x + 12.0, y, x + w - 122.0, y + 34.0),
                &self.renderer.font_small,
                p.text_primary,
                false,
                false,
                true,
            );
            self.draw_button(
                rect(x + w - 114.0, y + 5.0, x + w - 34.0, y + 29.0),
                "一键安装",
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

        // Compact 1-row monitor strip + sync toggle + import button
        let bar_rc = rect(x, y, x + w, y + 42.0);
        self.renderer.fill_round_rect(bar_rc, 8.0, p.card_bg);
        self.renderer
            .stroke_round_rect(bar_rc, 8.0, p.card_border, 1.0);

        let mons = self
            .telemetry
            .as_ref()
            .map(|t| t.monitors.clone())
            .unwrap_or_default();

        if mons.is_empty() {
            self.renderer.draw_text(
                "未连接后台守护进程（请启动 tinyflow.exe）",
                rect(x + 12.0, y, x + w - 210.0, y + 42.0),
                &self.renderer.font_small,
                p.text_secondary,
                false,
                false,
                true,
            );
        } else {
            let mut mx = x + 8.0;
            let avail = (w - 220.0).max(160.0);
            let chip_w = ((avail - (mons.len().saturating_sub(1) as f32 * 6.0))
                / mons.len().max(1) as f32)
                .clamp(120.0, 210.0);
            for (idx, m) in mons.iter().enumerate() {
                let mrc = rect(mx, y + 6.0, mx + chip_w, y + 36.0);
                let sel = self.selected_monitor == idx;
                self.renderer.fill_round_rect(
                    mrc,
                    6.0,
                    if sel { p.nav_selected } else { p.control_bg },
                );
                if sel {
                    self.renderer.stroke_round_rect(mrc, 6.0, p.accent, 1.4);
                }
                self.renderer
                    .fill_circle(mx + 12.0, y + 21.0, 3.8, state_color(&p, &m.state));
                let lbl = if m.is_primary {
                    format!("屏{}主 · {}×{} · {:.0}f", idx + 1, m.width, m.height, m.fps)
                } else {
                    format!("屏{} · {}×{} · {:.0}f", idx + 1, m.width, m.height, m.fps)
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

        // Compact "全屏同步" pill + "+ 导入视频" primary CTA
        let sync_rc = rect(x + w - 196.0, y + 7.0, x + w - 114.0, y + 35.0);
        let sync_on = self.config.same_on_all_monitors;
        self.renderer.fill_round_rect(
            sync_rc,
            6.0,
            if sync_on { p.nav_selected } else { p.control_bg },
        );
        self.renderer.stroke_round_rect(
            sync_rc,
            6.0,
            if sync_on { p.accent } else { p.control_border },
            1.0,
        );
        self.renderer.draw_text(
            if sync_on { "✓ 全屏同步" } else { "独立分屏" },
            sync_rc,
            &self.renderer.font_small,
            p.text_primary,
            true,
            false,
            true,
        );
        self.hits.push(HitRegion {
            rect: sync_rc,
            action: Action::ToggleSameOnAll,
        });

        self.draw_button(
            rect(x + w - 106.0, y + 7.0, x + w - 8.0, y + 35.0),
            "+ 导入视频",
            true,
            Action::ImportVideo,
        );
        y += 52.0;

        let active_path = self.active_video_for_selected().to_string();
        let lib = self.config.library.clone();

        if lib.is_empty() {
            // First-run 3-step onboarding dropzone
            let card = rect(x, y, x + w, y + 210.0);
            self.renderer.fill_round_rect(card, 10.0, p.card_bg);
            self.renderer
                .stroke_round_rect(card, 10.0, p.control_border, 1.2);
            self.renderer.draw_text(
                "3 步上手 TinyFlow 极致省电视频壁纸",
                rect(x + 20.0, y + 20.0, x + w - 20.0, y + 46.0),
                &self.renderer.font_title,
                p.text_primary,
                true,
                false,
                true,
            );
            self.renderer.draw_text(
                "直接将任意 MP4 / MOV / MKV / WebM 文件拖入此窗口，或点击下方按钮选择",
                rect(x + 20.0, y + 48.0, x + w - 20.0, y + 70.0),
                &self.renderer.font_body,
                p.text_secondary,
                true,
                false,
                true,
            );

            let steps = [
                ("1. 导入循环视频", "支持本地 1080p/4K MP4"),
                ("2. 核显 MPO 直扫", "零 3D 着色器 · 遮挡自动休眠"),
                ("3. 关窗即 0 内存", "随时点右下角托盘唤出设置"),
            ];
            let sg = 10.0;
            let sw = (w - 40.0 - sg * 2.0) / 3.0;
            for (i, (st, sd)) in steps.iter().enumerate() {
                let sx = x + 20.0 + i as f32 * (sw + sg);
                let src = rect(sx, y + 84.0, sx + sw, y + 142.0);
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
                    rect(sx + 10.0, y + 114.0, sx + sw - 10.0, y + 134.0),
                    &self.renderer.font_small,
                    p.text_secondary,
                    true,
                    false,
                    true,
                );
            }

            let cta_w = 160.0;
            self.draw_button(
                rect(
                    x + (w - cta_w) * 0.5,
                    y + 160.0,
                    x + (w + cta_w) * 0.5,
                    y + 194.0,
                ),
                "+ 选择首个视频壁纸",
                true,
                Action::ImportVideo,
            );
            y += 222.0;
        } else {
            // Compact 3-column 16:9 gallery with bottom dark scrim overlay (zero wasted vertical bar)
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
                let hovered = pt_in_rect(self.mouse_x, self.mouse_y, crc);

                let inner = rect(cx + 2.0, cy + 2.0, cx + card_w - 2.0, cy + card_h - 2.0);
                if !self.renderer.draw_thumbnail(path, inner) {
                    self.renderer.fill_round_rect(inner, 6.0, p.control_bg);
                    self.renderer.draw_text(
                        "提取封面...",
                        inner,
                        &self.renderer.font_small,
                        p.text_secondary,
                        true,
                        false,
                        true,
                    );
                }

                // Bottom frosted dark scrim for crisp filename legibility
                let scrim = rect(cx + 2.0, cy + card_h - 28.0, cx + card_w - 2.0, cy + card_h - 2.0);
                self.renderer
                    .fill_round_rect(scrim, 4.0, rgba(8, 12, 18, if hovered { 0.80 } else { 0.66 }));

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

                if is_active {
                    let badge = rect(cx + 8.0, cy + 8.0, cx + 54.0, cy + 25.0);
                    self.renderer.fill_round_rect(badge, 4.0, p.accent);
                    self.renderer.draw_text(
                        "使用中",
                        badge,
                        &self.renderer.font_caption,
                        p.accent_text,
                        true,
                        false,
                        true,
                    );
                }

                self.renderer.stroke_round_rect(
                    crc,
                    7.0,
                    if is_active {
                        p.accent
                    } else if hovered {
                        p.control_border
                    } else {
                        p.card_border
                    },
                    if is_active { 2.2 } else { 1.0 },
                );

                self.hits.push(HitRegion {
                    rect: crc,
                    action: Action::ApplyVideo(path.clone()),
                });

                // Subtle hover delete button on bottom-right scrim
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

            let rows = (lib.len() + cols - 1) / cols;
            y += rows as f32 * (card_h + gap) + 4.0;
            self.renderer.draw_text(
                "提示：可直接拖拽本地 MP4 文件到窗口导入；关闭设置窗口后后台 0 UI 内存占用",
                rect(x, y, x + w, y + 20.0),
                &self.renderer.font_small,
                p.text_secondary,
                false,
                false,
                true,
            );
            y += 22.0;
        }

        y
    }

    /// Compact single-screen Playback & Eco settings (zero scrolling on default 760x520!).
    fn draw_eco_playback_page(&mut self, x: f32, mut y: f32, w: f32) -> f32 {
        // Section 1: 画面与帧率
        y = self.draw_section_label(x, y, w, "画面与帧率");
        let grp1 = rect(x, y, x + w, y + 84.0);
        self.renderer.fill_round_rect(grp1, 9.0, self.palette.card_bg);
        self.renderer
            .stroke_round_rect(grp1, 9.0, self.palette.card_border, 1.0);

        self.draw_inline_segmented(
            x,
            y,
            w,
            "画面填充",
            "硬件叠加层直接裁切缩放",
            &[
                ("铺满裁切", ScaleMode::Cover),
                ("完整居中", ScaleMode::Contain),
                ("拉伸", ScaleMode::Stretch),
            ],
            self.config.scale_mode,
            Action::SetScaleMode,
        );
        self.renderer.draw_line(
            x + 12.0,
            y + 42.0,
            x + w - 12.0,
            y + 42.0,
            self.palette.divider,
            1.0,
        );
        self.draw_inline_segmented(
            x,
            y + 42.0,
            w,
            "帧率上限",
            "超帧视频保持 1.0x 原速抽帧",
            &[
                ("24 fps", 24u32),
                ("30 推荐", 30u32),
                ("60 fps", 60u32),
                ("原帧", 0u32),
            ],
            self.config.fps_cap,
            Action::SetFpsCap,
        );
        y += 94.0;

        // Section 2: 遮挡与显存回收
        y = self.draw_section_label(x, y, w, "遮挡暂停与显存回收");
        let grp2 = rect(x, y, x + w, y + 126.0);
        self.renderer.fill_round_rect(grp2, 9.0, self.palette.card_bg);
        self.renderer
            .stroke_round_rect(grp2, 9.0, self.palette.card_border, 1.0);

        self.draw_inline_segmented(
            x,
            y,
            w,
            "遮挡检测",
            "支持多窗口拼贴与虚拟桌面过滤",
            &[
                ("智能单屏", OcclusionMode::SmartPerMonitor),
                ("仅最大化", OcclusionMode::MaximizedOnly),
                ("关闭", OcclusionMode::Never),
            ],
            self.config.occlusion_mode,
            Action::SetOcclusionMode,
        );
        self.renderer.draw_line(
            x + 12.0,
            y + 42.0,
            x + w - 12.0,
            y + 42.0,
            self.palette.divider,
            1.0,
        );
        self.draw_inline_segmented(
            x,
            y + 42.0,
            w,
            "深度休眠",
            "遮挡超时释放解码器与显存",
            &[
                ("5s", 5u32),
                ("15s", 15u32),
                ("30s", 30u32),
                ("60s", 60u32),
                ("关", 0u32),
            ],
            self.config.hibernate_delay_secs,
            Action::SetHibernateDelay,
        );
        self.renderer.draw_line(
            x + 12.0,
            y + 84.0,
            x + w - 12.0,
            y + 84.0,
            self.palette.divider,
            1.0,
        );
        self.draw_paired_toggles(
            x,
            y + 84.0,
            w,
            ("全屏游戏立刻释放显存", self.config.hibernate_on_fullscreen, Action::ToggleHibernateFullscreen),
            ("Win11 节电模式自动休眠", self.config.pause_on_battery_saver, Action::TogglePauseBatterySaver),
        );
        y += 136.0;

        // Section 3: 笔记本硬件节能
        y = self.draw_section_label(x, y, w, "笔记本与硬件能效");
        let grp3 = rect(x, y, x + w, y + 84.0);
        self.renderer.fill_round_rect(grp3, 9.0, self.palette.card_bg);
        self.renderer
            .stroke_round_rect(grp3, 9.0, self.palette.card_border, 1.0);

        self.draw_inline_segmented(
            x,
            y,
            w,
            "电池供电",
            "拔电自动降帧或直接休眠",
            &[
                ("自动休眠", BatteryPolicy::Pause),
                ("20 fps", BatteryPolicy::Fps20),
                ("24 fps", BatteryPolicy::Fps24),
                ("保持", BatteryPolicy::Normal),
            ],
            self.config.battery_policy,
            Action::SetBatteryPolicy,
        );
        self.renderer.draw_line(
            x + 12.0,
            y + 42.0,
            x + w - 12.0,
            y + 42.0,
            self.palette.divider,
            1.0,
        );
        self.draw_paired_toggles(
            x,
            y + 42.0,
            w,
            ("优先核显（防唤醒独显）", self.config.prefer_igpu, Action::TogglePreferIgpu),
            ("Win11 EcoQoS 小核调度", self.config.eco_qos, Action::ToggleEcoQos),
        );
        y += 92.0;

        y
    }

    /// Compact System, Installation Management & Live Hardware Diagnostics tab.
    fn draw_system_diag_page(&mut self, x: f32, mut y: f32, w: f32) -> f32 {
        let p = self.palette;

        // 4-column single-row live telemetry KPI strip
        y = self.draw_section_label(x, y, w, "实时硬件与功耗遥测");
        if let Some(tele) = self.telemetry.clone() {
            let gap = 8.0;
            let kw = (w - gap * 3.0) / 4.0;
            let kh = 54.0;
            let kpis = [
                (
                    "工作集内存",
                    format!("{:.1} MB", tele.working_set_mb),
                    if tele.eco_qos_active { "EcoQoS 已开" } else { "常规调度" },
                ),
                (
                    "绑定显卡",
                    short_gpu_name(&tele.adapter_name),
                    if tele.is_low_power_gpu { "核显低功耗" } else { "独立显卡" },
                ),
                (
                    "桌面拓扑",
                    if tele.topology.contains("24H2") {
                        "24H2+ Raised".to_string()
                    } else {
                        tele.topology.clone()
                    },
                    "重启自愈就绪",
                ),
                (
                    "供电与时钟",
                    if tele.on_battery {
                        if tele.battery_saver { "电池·节电" } else { "电池供电" }
                    } else {
                        "交流供电"
                    }
                    .to_string(),
                    "零 1ms 时钟污染",
                ),
            ];

            for (i, (lbl, val, sub)) in kpis.iter().enumerate() {
                let kx = x + i as f32 * (kw + gap);
                let krc = rect(kx, y, kx + kw, y + kh);
                self.renderer.fill_round_rect(krc, 8.0, p.card_bg);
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
                self.renderer.fill_round_rect(mrc, 8.0, p.card_bg);
                self.renderer
                    .stroke_round_rect(mrc, 8.0, p.card_border, 1.0);
                self.renderer
                    .fill_circle(x + 14.0, y + 16.0, 4.0, state_color(&p, &m.state));

                let hw = if m.state == "Hibernated" || m.state == "NoVideo" {
                    "已休眠"
                } else if m.hw_decode {
                    "D3D11VA 硬解"
                } else {
                    "软件解码"
                };
                let l1 = format!(
                    "显示器 {} ({}×{})  ·  {}  ·  {}  ·  {}  ·  {:.1} fps",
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
                    "未选择视频".to_string()
                } else {
                    format!("片源 ({}×{}): {}", m.video_w, m.video_h, m.video_path)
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
            self.renderer.fill_round_rect(empty, 8.0, p.card_bg);
            self.renderer
                .stroke_round_rect(empty, 8.0, p.card_border, 1.0);
            self.renderer.draw_text(
                "守护进程未运行（双击 tinyflow.exe 启动后此处将实时显示 MPO / 显卡 / 内存）",
                empty,
                &self.renderer.font_small,
                p.text_secondary,
                true,
                false,
                true,
            );
            y += 52.0;
        }

        // Installation, Autostart & Maintenance card
        y += 4.0;
        y = self.draw_section_label(x, y, w, "本机安装与系统维护");
        let card = rect(x, y, x + w, y + 132.0);
        self.renderer.fill_round_rect(card, 9.0, p.card_bg);
        self.renderer
            .stroke_round_rect(card, 9.0, p.card_border, 1.0);

        let (status_dot, status_text, is_installed) = match &self.install_status {
            InstallStatus::InstalledAndRunningFromInstallDir => (
                p.status_active,
                format!(
                    "已规范安装  ·  {}",
                    crate::install::installed_exe_path().display()
                ),
                true,
            ),
            InstallStatus::InstalledElsewhere(p_exe) => (
                p.status_eco,
                format!("本机已安装于 {}（当前为外部副本运行）", p_exe.display()),
                false,
            ),
            InstallStatus::PortableInDownloads => (
                p.status_eco,
                "便携运行于下载/临时目录 · 建议一键安装至 %LOCALAPPDATA%\\TinyFlow".to_string(),
                false,
            ),
            InstallStatus::Portable => (
                p.status_paused,
                "绿色便携模式 · 可选安装到本机（注册开始菜单与系统应用卸载列表）".to_string(),
                false,
            ),
        };

        self.renderer
            .fill_circle(x + 15.0, y + 20.0, 4.0, status_dot);
        self.renderer.draw_text(
            &status_text,
            rect(x + 26.0, y + 8.0, x + w - 12.0, y + 32.0),
            &self.renderer.font_body_semi,
            p.text_primary,
            false,
            false,
            true,
        );

        self.renderer
            .draw_line(x + 12.0, y + 38.0, x + w - 12.0, y + 38.0, p.divider, 1.0);

        // Row 2: Autostart toggle + Open folder + GitHub Releases
        let auto_rc = rect(x + 12.0, y + 42.0, x + 235.0, y + 76.0);
        self.renderer.draw_text(
            "随 Windows 开机自启动",
            rect(x + 14.0, y + 42.0, x + 178.0, y + 76.0),
            &self.renderer.font_body,
            p.text_primary,
            false,
            false,
            true,
        );
        self.draw_toggle_pill(x + 186.0, y + 49.0, self.config.autostart);
        self.hits.push(HitRegion {
            rect: auto_rc,
            action: Action::ToggleAutostart,
        });

        self.draw_button(
            rect(x + w - 212.0, y + 46.0, x + w - 114.0, y + 72.0),
            "打开数据目录",
            false,
            Action::OpenInstallFolder,
        );
        self.draw_button(
            rect(x + w - 106.0, y + 46.0, x + w - 12.0, y + 72.0),
            "检查新版本",
            false,
            Action::OpenReleases,
        );

        self.renderer
            .draw_line(x + 12.0, y + 82.0, x + w - 12.0, y + 82.0, p.divider, 1.0);

        // Row 3: 4 compact maintenance action buttons
        let bg = 8.0;
        let bw = (w - 24.0 - bg * 3.0) / 4.0;
        let by1 = y + 90.0;
        let by2 = y + 122.0;

        self.draw_button(
            rect(x + 12.0, by1, x + 12.0 + bw, by2),
            if is_installed {
                "修复快捷方式"
            } else {
                "一键安装到本机"
            },
            !is_installed,
            Action::InstallToMachine,
        );
        self.draw_button(
            rect(x + 12.0 + (bw + bg), by1, x + 12.0 + bw * 2.0 + bg, by2),
            "重建桌面层",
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
            "回收显存/内存",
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
                "确认卸载？"
            } else {
                "卸载 TinyFlow"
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

        y + 140.0
    }

    fn draw_section_label(&self, x: f32, y: f32, w: f32, title: &str) -> f32 {
        self.renderer.draw_text(
            title,
            rect(x + 2.0, y, x + w, y + 20.0),
            &self.renderer.font_heading,
            self.palette.text_secondary,
            false,
            false,
            true,
        );
        y + 22.0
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
        let seg_area_w = (w * 0.56).clamp(240.0, 390.0);
        let left_max = x + w - seg_area_w - 16.0;

        self.renderer.draw_text(
            title,
            rect(x + 14.0, y + 4.0, left_max, y + 23.0),
            &self.renderer.font_body_semi,
            p.text_primary,
            false,
            false,
            true,
        );
        self.renderer.draw_text(
            sub,
            rect(x + 14.0, y + 22.0, left_max, y + 38.0),
            &self.renderer.font_caption,
            p.text_secondary,
            false,
            false,
            true,
        );

        let gap = 5.0;
        let n = options.len().max(1);
        let bw = (seg_area_w - gap * (n - 1) as f32) / n as f32;
        let start_x = x + w - 12.0 - seg_area_w;

        for (i, (lbl, val)) in options.iter().enumerate() {
            let bx = start_x + i as f32 * (bw + gap);
            let brc = rect(bx, y + 8.0, bx + bw, y + 34.0);
            let active = *val == current;
            let hov = pt_in_rect(self.mouse_x, self.mouse_y, brc);

            if active {
                self.renderer.fill_round_rect(brc, 6.0, p.accent);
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
            .draw_line(mid, y + 8.0, mid, y + 34.0, p.divider, 1.0);

        let lrc = rect(x + 4.0, y + 2.0, mid - 4.0, y + 40.0);
        if pt_in_rect(self.mouse_x, self.mouse_y, lrc) {
            self.renderer.fill_round_rect(lrc, 6.0, p.nav_hover);
        }
        self.renderer.draw_text(
            left.0,
            rect(x + 14.0, y + 2.0, mid - 58.0, y + 40.0),
            &self.renderer.font_body,
            p.text_primary,
            false,
            false,
            true,
        );
        self.draw_toggle_pill(mid - 52.0, y + 11.0, left.1);
        self.hits.push(HitRegion {
            rect: lrc,
            action: left.2,
        });

        let rrc = rect(mid + 4.0, y + 2.0, x + w - 4.0, y + 40.0);
        if pt_in_rect(self.mouse_x, self.mouse_y, rrc) {
            self.renderer.fill_round_rect(rrc, 6.0, p.nav_hover);
        }
        self.renderer.draw_text(
            right.0,
            rect(mid + 14.0, y + 2.0, x + w - 58.0, y + 40.0),
            &self.renderer.font_body,
            p.text_primary,
            false,
            false,
            true,
        );
        self.draw_toggle_pill(x + w - 52.0, y + 11.0, right.1);
        self.hits.push(HitRegion {
            rect: rrc,
            action: right.2,
        });
    }

    fn draw_toggle_pill(&self, x: f32, y: f32, on: bool) {
        let p = self.palette;
        let sw = rect(x, y, x + 38.0, y + 20.0);
        if on {
            self.renderer.fill_round_rect(sw, 10.0, p.accent);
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
            self.renderer.fill_round_rect(
                brc,
                6.0,
                if hov { p.accent_hover } else { p.accent },
            );
            self.renderer.draw_text(
                label,
                brc,
                &self.renderer.font_body_semi,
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
        let top = h - STATUS_BAR_H;
        self.renderer.draw_line(0.0, top, w, top, p.divider, 1.0);

        let (dot_color, left_text) = if let Some(ref t) = self.telemetry {
            let (st, path, fps) = t
                .monitors
                .first()
                .map(|m| (m.state.as_str(), m.render_path.as_str(), m.fps))
                .unwrap_or(("Idle", "Idle", 0.0));
            (
                state_color(&p, st),
                format!(
                    "{} · {} · {} · {:.0}fps · 内存 {:.1} MB",
                    st,
                    short_gpu_name(&t.adapter_name),
                    path,
                    fps,
                    t.working_set_mb
                ),
            )
        } else {
            (
                p.text_secondary,
                "守护进程未运行 · 关闭本窗自动释放 100% UI 内存".to_string(),
            )
        };

        self.renderer
            .fill_circle(16.0, top + STATUS_BAR_H * 0.5, 3.6, dot_color);
        self.renderer.draw_text(
            &left_text,
            rect(26.0, top, w - 210.0, h),
            &self.renderer.font_caption,
            p.text_secondary,
            false,
            false,
            true,
        );

        if let Some(ref toast) = self.toast {
            self.renderer.draw_text(
                toast,
                rect(w - 220.0, top, w - 14.0, h),
                &self.renderer.font_caption,
                p.accent,
                false,
                true,
                true,
            );
        }
    }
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

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_GETMINMAXINFO && lparam.0 != 0 {
        let dpi = GetDpiForWindow(hwnd).max(96) as i32;
        let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
        mmi.ptMinTrackSize.x = (MIN_W_DIP * dpi) / 96;
        mmi.ptMinTrackSize.y = (MIN_H_DIP * dpi) / 96;
        return LRESULT(0);
    }

    let handled = SETTINGS_APP.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(app) = borrow.as_mut() else {
            return false;
        };

        match msg {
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
                if lparam.0 != 0 {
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
                }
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
            WM_SETTINGCHANGE => {
                app.palette = ThemePalette::from_system();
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
                app.handle_click();
                true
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
        }
    });

    if handled {
        LRESULT(if msg == WM_ERASEBKGND { 1 } else { 0 })
    } else {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}
