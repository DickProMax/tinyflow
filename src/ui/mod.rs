pub mod renderer;
pub mod theme;
pub mod thumbnails;

use std::cell::RefCell;
use std::path::Path;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DispatchMessageW, FindWindowW, GetClientRect,
    GetMessageW, KillTimer, LoadCursorW, PostQuitMessage, RegisterClassExW, SendMessageW,
    SetCursor, SetForegroundWindow, SetTimer, ShowWindow, TranslateMessage, CW_USEDEFAULT, HICON,
    ICON_BIG, ICON_SMALL, IDC_ARROW, IDC_HAND, MSG, SW_RESTORE, SW_SHOW, WM_DESTROY, WM_DPICHANGED,
    WM_DROPFILES, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT,
    WM_SETTINGCHANGE, WM_SETICON, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_EX_ACCEPTFILES,
    WS_EX_NOREDIRECTIONBITMAP, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

use crate::config::{
    is_supported_video_file, set_autostart_enabled, AppConfig, BatteryPolicy, OcclusionMode,
    ScaleMode,
};
use crate::icon::create_app_icon;
use crate::ipc::{self, DaemonTelemetry};
use crate::tray::pick_video_file;
use renderer::D2DRenderer;
use theme::{apply_win11_mica, rgba, ThemePalette};
use thumbnails::{ThumbnailLoader, WM_THUMBNAIL_READY};

const SETTINGS_CLASS: PCWSTR = w!("TinyFlowSettingsWindow");
const TIMER_TELEMETRY_POLL: usize = 101;
const NAV_WIDTH: f32 = 192.0;
const STATUS_BAR_H: f32 = 34.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Library,
    Power,
    Playback,
    Diagnostics,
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
    ReattachDesktop,
    TrimVram,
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
}

thread_local! {
    static SETTINGS_APP: RefCell<Option<SettingsApp>> = const { RefCell::new(None) };
}

/// Entry point for the isolated `tinyflow.exe --settings` process.
/// When the window closes, the entire process exits and releases 100% of UI memory.
pub fn run_settings_window() {
    unsafe {
        // Single settings window guard: bring existing window to front if already open.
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

        let Ok(hwnd) = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_ACCEPTFILES,
            SETTINGS_CLASS,
            w!("TinyFlow 设置"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            960,
            640,
            None,
            None,
            hinst,
            None,
        ) else {
            CoUninitialize();
            return;
        };

        let icon = create_app_icon();
        if let Some(ic) = icon {
            SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_BIG as usize), LPARAM(ic.0 as isize));
            SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_SMALL as usize), LPARAM(ic.0 as isize));
        }

        DragAcceptFiles(hwnd, true);

        let palette = ThemePalette::from_system();
        apply_win11_mica(hwnd, palette.dark);

        let mut cr = windows::Win32::Foundation::RECT::default();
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

        let mut app = SettingsApp {
            hwnd,
            renderer,
            palette,
            config,
            telemetry,
            thumbs,
            tab: Tab::Library,
            selected_monitor: 0,
            mouse_x: -1.0,
            mouse_y: -1.0,
            scroll_y: 0.0,
            max_scroll: 0.0,
            hits: Vec::new(),
            icon,
            toast: None,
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
            self.toast = Some("已保存配置（守护进程未运行）".to_string());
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
            self.toast = Some("仅支持 MP4 / MOV / MKV / WMV / WebM 视频".to_string());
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
        self.save_and_reload("已切换壁纸并实时生效");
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
            return;
        };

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
                self.save_and_reload("已从壁纸库移除");
            }
            Action::ToggleSameOnAll => {
                self.config.same_on_all_monitors = !self.config.same_on_all_monitors;
                self.save_and_reload("已更新多屏同步策略");
            }
            Action::SetOcclusionMode(m) => {
                self.config.occlusion_mode = m;
                self.save_and_reload("已更新窗口遮挡检测策略");
            }
            Action::ToggleHibernateFullscreen => {
                self.config.hibernate_on_fullscreen = !self.config.hibernate_on_fullscreen;
                self.save_and_reload("已更新全屏游戏显存回收策略");
            }
            Action::SetHibernateDelay(secs) => {
                self.config.hibernate_delay_secs = secs;
                self.save_and_reload("已更新延迟休眠时间");
            }
            Action::SetBatteryPolicy(p) => {
                self.config.battery_policy = p;
                self.save_and_reload("已更新电池省电策略");
            }
            Action::TogglePauseBatterySaver => {
                self.config.pause_on_battery_saver = !self.config.pause_on_battery_saver;
                self.save_and_reload("已更新 Win11 节电模式联动");
            }
            Action::TogglePreferIgpu => {
                self.config.prefer_igpu = !self.config.prefer_igpu;
                self.save_and_reload("已切换显卡偏好（已重建渲染设备）");
            }
            Action::ToggleEcoQos => {
                self.config.eco_qos = !self.config.eco_qos;
                self.save_and_reload("已更新 Win11 EcoQoS 能效调度");
            }
            Action::SetScaleMode(m) => {
                self.config.scale_mode = m;
                self.save_and_reload("已更新画面填充模式");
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
                        "已开启开机自启动"
                    } else {
                        "已关闭开机自启动"
                    });
                }
            }
            Action::ToggleManualPause => {
                self.config.manual_paused = !self.config.manual_paused;
                self.save_and_reload(if self.config.manual_paused {
                    "已暂停动态壁纸"
                } else {
                    "已恢复播放"
                });
            }
            Action::ReattachDesktop => {
                let _ = ipc::send_command("REATTACH");
                self.telemetry = ipc::query_telemetry();
                self.toast = Some("已重建 Win11 桌面挂载层".to_string());
                self.request_repaint();
            }
            Action::TrimVram => {
                let _ = ipc::send_command("TRIM");
                self.telemetry = ipc::query_telemetry();
                self.toast = Some("已主动触发显存与内存回收".to_string());
                self.request_repaint();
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
        let content_h = (h - STATUS_BAR_H).max(100.0);

        self.hits.clear();
        self.renderer.begin_frame();

        self.draw_sidebar(content_h);
        self.renderer.draw_line(
            NAV_WIDTH,
            0.0,
            NAV_WIDTH,
            content_h,
            self.palette.divider,
            1.0,
        );

        // Clip scrollable right pane cleanly
        let content_clip = D2D_RECT_F {
            left: NAV_WIDTH + 1.0,
            top: 0.0,
            right: w,
            bottom: content_h,
        };
        unsafe {
            self.renderer.dc.PushAxisAlignedClip(
                &content_clip,
                windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_ALIASED,
            );
        }

        let content_x = NAV_WIDTH + 24.0;
        let content_w = (w - NAV_WIDTH - 48.0).max(260.0);
        let y_start = 22.0 - self.scroll_y;
        let end_y = match self.tab {
            Tab::Library => self.draw_library_page(content_x, y_start, content_w),
            Tab::Power => self.draw_power_page(content_x, y_start, content_w),
            Tab::Playback => self.draw_playback_page(content_x, y_start, content_w),
            Tab::Diagnostics => self.draw_diagnostics_page(content_x, y_start, content_w),
        };

        let total_content_h = end_y - y_start + 36.0;
        self.max_scroll = (total_content_h - content_h).max(0.0);
        if self.scroll_y > self.max_scroll {
            self.scroll_y = self.max_scroll;
        }

        // Subtle scrollbar indicator when scrollable
        if self.max_scroll > 4.0 {
            let track_h = content_h - 24.0;
            let thumb_h = ((content_h / total_content_h) * track_h).clamp(28.0, track_h);
            let thumb_y = 12.0 + (self.scroll_y / self.max_scroll) * (track_h - thumb_h);
            let sb = D2D_RECT_F {
                left: w - 8.0,
                top: thumb_y,
                right: w - 4.0,
                bottom: thumb_y + thumb_h,
            };
            self.renderer
                .fill_round_rect(sb, 2.0, self.palette.control_border);
        }

        unsafe {
            self.renderer.dc.PopAxisAlignedClip();
        }

        self.draw_status_bar(w, h);
        self.renderer.end_frame();
    }

    fn draw_sidebar(&mut self, content_h: f32) {
        let p = self.palette;
        let r = &self.renderer;

        // Brand title
        r.draw_text(
            "TinyFlow",
            rect(20.0, 18.0, NAV_WIDTH - 16.0, 46.0),
            &r.font_title,
            p.text_primary,
            false,
            false,
            true,
        );
        r.draw_text(
            "Win11 极致省电视频壁纸",
            rect(20.0, 46.0, NAV_WIDTH - 12.0, 64.0),
            &r.font_small,
            p.text_secondary,
            false,
            false,
            true,
        );

        let nav_items = [
            (Tab::Library, "壁纸库"),
            (Tab::Power, "节能策略"),
            (Tab::Playback, "播放与显示"),
            (Tab::Diagnostics, "实时监控"),
        ];

        let mut y = 82.0;
        for (tab, label) in nav_items {
            let item_rc = rect(12.0, y, NAV_WIDTH - 12.0, y + 38.0);
            let selected = self.tab == tab;
            let hovered = pt_in_rect(self.mouse_x, self.mouse_y, item_rc);

            if selected {
                self.renderer.fill_round_rect(item_rc, 7.0, p.nav_selected);
                // Fluent left active accent pill
                self.renderer.fill_round_rect(
                    rect(14.0, y + 10.0, 17.5, y + 28.0),
                    2.0,
                    p.accent,
                );
            } else if hovered {
                self.renderer.fill_round_rect(item_rc, 7.0, p.nav_hover);
            }

            let font = if selected {
                &self.renderer.font_body_semi
            } else {
                &self.renderer.font_body
            };
            self.renderer.draw_text(
                label,
                rect(28.0, y, NAV_WIDTH - 16.0, y + 38.0),
                font,
                p.text_primary,
                false,
                false,
                true,
            );
            self.hits.push(HitRegion {
                rect: item_rc,
                action: Action::SelectTab(tab),
            });
            y += 44.0;
        }

        // Bottom quick controls inside sidebar
        let pause_rc = rect(14.0, content_h - 86.0, NAV_WIDTH - 14.0, content_h - 52.0);
        let pause_label = if self.config.manual_paused {
            "▶ 恢复播放"
        } else {
            "⏸ 暂停壁纸"
        };
        self.draw_button(pause_rc, pause_label, false, Action::ToggleManualPause);

        let quit_rc = rect(14.0, content_h - 44.0, NAV_WIDTH - 14.0, content_h - 14.0);
        let quit_hover = pt_in_rect(self.mouse_x, self.mouse_y, quit_rc);
        if quit_hover {
            self.renderer.fill_round_rect(quit_rc, 6.0, p.nav_hover);
        }
        self.renderer.draw_text(
            "退出后台守护进程",
            quit_rc,
            &self.renderer.font_small,
            p.danger,
            true,
            false,
            true,
        );
        self.hits.push(HitRegion {
            rect: quit_rc,
            action: Action::QuitDaemon,
        });
    }

    fn draw_library_page(&mut self, x: f32, mut y: f32, w: f32) -> f32 {
        let p = self.palette;

        // Page header + Import button
        self.renderer.draw_text(
            "壁纸库",
            rect(x, y, x + 220.0, y + 30.0),
            &self.renderer.font_title,
            p.text_primary,
            false,
            false,
            true,
        );
        self.draw_button(
            rect(x + w - 138.0, y, x + w, y + 32.0),
            "+ 导入视频",
            true,
            Action::ImportVideo,
        );
        y += 44.0;

        // Multi-monitor visual topology card
        let mon_card = rect(x, y, x + w, y + 112.0);
        self.renderer.fill_round_rect(mon_card, 10.0, p.card_bg);
        self.renderer
            .stroke_round_rect(mon_card, 10.0, p.card_border, 1.0);

        self.renderer.draw_text(
            "显示器布局（点击选择要设置的屏幕，或直接拖放 MP4 到窗口）",
            rect(x + 16.0, y + 10.0, x + w - 16.0, y + 30.0),
            &self.renderer.font_small,
            p.text_secondary,
            false,
            false,
            true,
        );

        let mons = self
            .telemetry
            .as_ref()
            .map(|t| t.monitors.clone())
            .unwrap_or_default();

        if mons.is_empty() {
            self.renderer.draw_text(
                "未连接到后台守护进程（请先运行 tinyflow.exe）",
                rect(x + 16.0, y + 46.0, x + w - 16.0, y + 86.0),
                &self.renderer.font_body,
                p.text_secondary,
                false,
                false,
                true,
            );
        } else {
            let mut mx = x + 16.0;
            let mw = ((w - 32.0 - (mons.len().saturating_sub(1) as f32 * 10.0))
                / mons.len().max(1) as f32)
                .clamp(140.0, 230.0);
            for (idx, m) in mons.iter().enumerate() {
                let mrc = rect(mx, y + 36.0, mx + mw, y + 98.0);
                let sel = self.selected_monitor == idx;
                let hov = pt_in_rect(self.mouse_x, self.mouse_y, mrc);
                self.renderer.fill_round_rect(
                    mrc,
                    8.0,
                    if hov { p.card_hover } else { p.control_bg },
                );
                self.renderer.stroke_round_rect(
                    mrc,
                    8.0,
                    if sel { p.accent } else { p.control_border },
                    if sel { 2.0 } else { 1.0 },
                );

                let title = if m.is_primary {
                    format!("屏 {} (主) · {}×{}", idx + 1, m.width, m.height)
                } else {
                    format!("屏 {} · {}×{}", idx + 1, m.width, m.height)
                };
                self.renderer.draw_text(
                    &title,
                    rect(mx + 10.0, y + 42.0, mx + mw - 10.0, y + 64.0),
                    &self.renderer.font_body_semi,
                    p.text_primary,
                    false,
                    false,
                    true,
                );

                let dot_color = state_color(&p, &m.state);
                self.renderer.fill_circle(mx + 16.0, y + 79.0, 4.0, dot_color);
                let sub = format!("{} · {:.0}fps", m.state, m.fps);
                self.renderer.draw_text(
                    &sub,
                    rect(mx + 26.0, y + 68.0, mx + mw - 10.0, y + 90.0),
                    &self.renderer.font_small,
                    p.text_secondary,
                    false,
                    false,
                    true,
                );

                self.hits.push(HitRegion {
                    rect: mrc,
                    action: Action::SelectMonitor(idx),
                });
                mx += mw + 10.0;
            }
        }
        y += 126.0;

        // Library section heading
        self.renderer.draw_text(
            &format!("本地视频壁纸 ({})", self.config.library.len()),
            rect(x, y, x + w, y + 26.0),
            &self.renderer.font_heading,
            p.text_primary,
            false,
            false,
            true,
        );
        y += 32.0;

        let active_path = self.active_video_for_selected().to_string();
        let lib = self.config.library.clone();

        if lib.is_empty() {
            let empty_rc = rect(x, y, x + w, y + 140.0);
            self.renderer.fill_round_rect(empty_rc, 10.0, p.card_bg);
            self.renderer
                .stroke_round_rect(empty_rc, 10.0, p.card_border, 1.0);
            self.renderer.draw_text(
                "尚未导入视频壁纸\n点击右上角「+ 导入视频」，或直接把 MP4/MOV/MKV 文件拖拽到此窗口",
                empty_rc,
                &self.renderer.font_body,
                p.text_secondary,
                true,
                false,
                true,
            );
            y += 152.0;
        } else {
            let cols = if w >= 660.0 { 3 } else { 2 };
            let gap = 12.0;
            let card_w = (w - gap * (cols - 1) as f32) / cols as f32;
            let thumb_h = card_w * 9.0 / 16.0;
            let card_h = thumb_h + 44.0;

            for (i, path) in lib.iter().enumerate() {
                let col = i % cols;
                let row = i / cols;
                let cx = x + col as f32 * (card_w + gap);
                let cy = y + row as f32 * (card_h + gap);
                let crc = rect(cx, cy, cx + card_w, cy + card_h);
                let is_active = !active_path.is_empty() && active_path.eq_ignore_ascii_case(path);
                let hovered = pt_in_rect(self.mouse_x, self.mouse_y, crc);

                self.renderer.fill_round_rect(
                    crc,
                    10.0,
                    if hovered { p.card_hover } else { p.card_bg },
                );

                // Thumbnail area
                let trc = rect(cx + 6.0, cy + 6.0, cx + card_w - 6.0, cy + 6.0 + thumb_h);
                if !self.renderer.draw_thumbnail(path, trc) {
                    self.renderer.fill_round_rect(trc, 6.0, p.control_bg);
                    self.renderer.draw_text(
                        "加载封面...",
                        trc,
                        &self.renderer.font_small,
                        p.text_secondary,
                        true,
                        false,
                        true,
                    );
                }

                // Active badge
                if is_active {
                    let badge = rect(cx + 12.0, cy + 12.0, cx + 64.0, cy + 32.0);
                    self.renderer.fill_round_rect(badge, 5.0, p.accent);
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

                // File name
                let fname = Path::new(path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(path);
                self.renderer.draw_text(
                    fname,
                    rect(cx + 10.0, cy + thumb_h + 10.0, cx + card_w - 34.0, cy + card_h - 6.0),
                    &self.renderer.font_body,
                    p.text_primary,
                    false,
                    false,
                    true,
                );

                // Border highlight
                self.renderer.stroke_round_rect(
                    crc,
                    10.0,
                    if is_active { p.accent } else { p.card_border },
                    if is_active { 2.0 } else { 1.0 },
                );

                // Card click applies video
                self.hits.push(HitRegion {
                    rect: crc,
                    action: Action::ApplyVideo(path.clone()),
                });

                // Delete button (pushed after card so it takes priority on hit-test)
                let del_rc = rect(
                    cx + card_w - 28.0,
                    cy + thumb_h + 14.0,
                    cx + card_w - 8.0,
                    cy + thumb_h + 34.0,
                );
                if hovered || pt_in_rect(self.mouse_x, self.mouse_y, del_rc) {
                    if pt_in_rect(self.mouse_x, self.mouse_y, del_rc) {
                        self.renderer
                            .fill_round_rect(del_rc, 4.0, rgba(248, 113, 113, 0.22));
                    }
                    self.renderer.draw_text(
                        "×",
                        del_rc,
                        &self.renderer.font_body_semi,
                        p.text_secondary,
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
            y += rows as f32 * (card_h + gap);
        }

        y
    }

    fn draw_power_page(&mut self, x: f32, mut y: f32, w: f32) -> f32 {
        let p = self.palette;
        self.renderer.draw_text(
            "节能策略",
            rect(x, y, x + w, y + 30.0),
            &self.renderer.font_title,
            p.text_primary,
            false,
            false,
            true,
        );
        y += 42.0;

        // Card 1: Occlusion Mode
        y = self.draw_segmented_card(
            x,
            y,
            w,
            "单屏遮挡自动暂停",
            "按显示器实时计算窗口遮挡（支持多窗口拼贴与 Win11 虚拟桌面过滤）",
            &[
                ("智能单屏", OcclusionMode::SmartPerMonitor),
                ("仅最大化", OcclusionMode::MaximizedOnly),
                ("关闭检测", OcclusionMode::Never),
            ],
            self.config.occlusion_mode,
            Action::SetOcclusionMode,
        );

        // Card 2: Fullscreen game immediate hibernate
        y = self.draw_toggle_card(
            x,
            y,
            w,
            "全屏游戏立即释放显存 (Hibernate + Trim)",
            "检测到独占/无边框全屏游戏时立即销毁解码器并归还 VRAM，游戏零影响",
            self.config.hibernate_on_fullscreen,
            Action::ToggleHibernateFullscreen,
        );

        // Card 3: Delay before deep hibernate
        y = self.draw_segmented_card(
            x,
            y,
            w,
            "遮挡后深度休眠延迟",
            "完全遮挡先秒级暂停，超过此时长后释放解码缓冲与显存（恢复约 60ms）",
            &[
                ("5 秒", 5u32),
                ("15 秒", 15u32),
                ("30 秒", 30u32),
                ("60 秒", 60u32),
                ("关闭", 0u32),
            ],
            self.config.hibernate_delay_secs,
            Action::SetHibernateDelay,
        );

        // Card 4: Battery policy
        y = self.draw_segmented_card(
            x,
            y,
            w,
            "笔记本电池供电策略",
            "拔掉电源后自动降低帧率或彻底休眠以延长续航",
            &[
                ("自动休眠", BatteryPolicy::Pause),
                ("降帧 20fps", BatteryPolicy::Fps20),
                ("降帧 24fps", BatteryPolicy::Fps24),
                ("保持原样", BatteryPolicy::Normal),
            ],
            self.config.battery_policy,
            Action::SetBatteryPolicy,
        );

        // Card 5: Win11 Battery Saver
        y = self.draw_toggle_card(
            x,
            y,
            w,
            "Win11 节电模式自动休眠",
            "系统开启省电模式（Energy Saver）时自动进入深度休眠",
            self.config.pause_on_battery_saver,
            Action::TogglePauseBatterySaver,
        );

        // Card 6: Prefer iGPU
        y = self.draw_toggle_card(
            x,
            y,
            w,
            "强制优先绑定核显 (Minimum Power GPU)",
            "双显卡笔记本避免唤醒独显，让独显保持 D3cold 0W 断电状态",
            self.config.prefer_igpu,
            Action::TogglePreferIgpu,
        );

        // Card 7: Win11 EcoQoS
        y = self.draw_toggle_card(
            x,
            y,
            w,
            "启用 Windows 11 EcoQoS 能效模式",
            "将守护进程锁定在混合架构小核（E-Core）调度，不触发大核睿频",
            self.config.eco_qos,
            Action::ToggleEcoQos,
        );

        y
    }

    fn draw_playback_page(&mut self, x: f32, mut y: f32, w: f32) -> f32 {
        let p = self.palette;
        self.renderer.draw_text(
            "播放与显示",
            rect(x, y, x + w, y + 30.0),
            &self.renderer.font_title,
            p.text_primary,
            false,
            false,
            true,
        );
        y += 42.0;

        y = self.draw_segmented_card(
            x,
            y,
            w,
            "画面填充模式",
            "硬件叠加层直接裁切缩放，零 3D 着色器开销",
            &[
                ("铺满裁切 (Cover)", ScaleMode::Cover),
                ("完整居中 (Contain)", ScaleMode::Contain),
                ("拉伸 (Stretch)", ScaleMode::Stretch),
            ],
            self.config.scale_mode,
            Action::SetScaleMode,
        );

        y = self.draw_segmented_card(
            x,
            y,
            w,
            "插电帧率上限",
            "限制最高呈现帧率并保持 1.0x 原速播放；推荐 30 FPS 平衡流畅度与极低功耗",
            &[
                ("24 FPS", 24u32),
                ("30 FPS (推荐)", 30u32),
                ("60 FPS", 60u32),
                ("视频原帧", 0u32),
            ],
            self.config.fps_cap,
            Action::SetFpsCap,
        );

        y = self.draw_toggle_card(
            x,
            y,
            w,
            "所有显示器同步播放同一视频",
            "关闭后可在「壁纸库」顶部点击不同显示器分别指定不同视频",
            self.config.same_on_all_monitors,
            Action::ToggleSameOnAll,
        );

        y = self.draw_toggle_card(
            x,
            y,
            w,
            "随 Windows 开机自动启动",
            "登录桌面后静默驻留系统托盘，不弹出设置窗口",
            self.config.autostart,
            Action::ToggleAutostart,
        );

        // Info card for config path
        let info_rc = rect(x, y, x + w, y + 58.0);
        self.renderer.fill_round_rect(info_rc, 10.0, p.card_bg);
        self.renderer
            .stroke_round_rect(info_rc, 10.0, p.card_border, 1.0);
        self.renderer.draw_text(
            "配置文件路径（纯文本 INI，零数据库依赖）",
            rect(x + 16.0, y + 10.0, x + w - 16.0, y + 28.0),
            &self.renderer.font_body_semi,
            p.text_primary,
            false,
            false,
            true,
        );
        let cfg_str = AppConfig::config_path().display().to_string();
        self.renderer.draw_text(
            &cfg_str,
            rect(x + 16.0, y + 30.0, x + w - 16.0, y + 48.0),
            &self.renderer.font_small,
            p.text_secondary,
            false,
            false,
            true,
        );
        y += 68.0;
        y
    }

    fn draw_diagnostics_page(&mut self, x: f32, mut y: f32, w: f32) -> f32 {
        let p = self.palette;
        self.renderer.draw_text(
            "实时监控与诊断",
            rect(x, y, x + w, y + 30.0),
            &self.renderer.font_title,
            p.text_primary,
            false,
            false,
            true,
        );
        y += 42.0;

        let Some(tele) = self.telemetry.clone() else {
            let rc = rect(x, y, x + w, y + 110.0);
            self.renderer.fill_round_rect(rc, 10.0, p.card_bg);
            self.renderer
                .stroke_round_rect(rc, 10.0, p.card_border, 1.0);
            self.renderer.draw_text(
                "当前未连接到 TinyFlow 守护进程\n请直接运行 tinyflow.exe 启动后台服务后再查看实时功耗与 MPO 诊断",
                rc,
                &self.renderer.font_body,
                p.text_secondary,
                true,
                false,
                true,
            );
            return y + 124.0;
        };

        // 2x2 KPI tiles
        let gap = 10.0;
        let kw = (w - gap) * 0.5;
        let kh = 68.0;
        let kpis = [
            (
                "守护进程工作集内存",
                format!("{:.1} MB", tele.working_set_mb),
                if tele.eco_qos_active {
                    "Win11 EcoQoS 小核模式已启用"
                } else {
                    "标准进程调度"
                },
            ),
            (
                "绑定渲染显卡",
                tele.adapter_name.clone(),
                if tele.is_low_power_gpu {
                    "低功耗优先 (iGPU)"
                } else {
                    "高性能显卡"
                },
            ),
            (
                "Windows 11 桌面拓扑",
                tele.topology.clone(),
                "支持 Explorer 重启自动重挂",
            ),
            (
                "系统电源状态",
                if tele.on_battery {
                    if tele.battery_saver {
                        "电池供电 · 节电模式已开".to_string()
                    } else {
                        "电池供电".to_string()
                    }
                } else {
                    "交流电源供电".to_string()
                },
                "无高分辨率时钟 (未调用 timeBeginPeriod)",
            ),
        ];

        for (i, (label, val, sub)) in kpis.iter().enumerate() {
            let col = i % 2;
            let row = i / 2;
            let kx = x + col as f32 * (kw + gap);
            let ky = y + row as f32 * (kh + gap);
            let krc = rect(kx, ky, kx + kw, ky + kh);
            self.renderer.fill_round_rect(krc, 10.0, p.card_bg);
            self.renderer
                .stroke_round_rect(krc, 10.0, p.card_border, 1.0);
            self.renderer.draw_text(
                label,
                rect(kx + 14.0, ky + 8.0, kx + kw - 14.0, ky + 24.0),
                &self.renderer.font_small,
                p.text_secondary,
                false,
                false,
                true,
            );
            self.renderer.draw_text(
                val,
                rect(kx + 14.0, ky + 25.0, kx + kw - 14.0, ky + 46.0),
                &self.renderer.font_heading,
                p.text_primary,
                false,
                false,
                true,
            );
            self.renderer.draw_text(
                sub,
                rect(kx + 14.0, ky + 46.0, kx + kw - 14.0, ky + 62.0),
                &self.renderer.font_small,
                p.text_secondary,
                false,
                false,
                true,
            );
        }
        y += 2.0 * (kh + gap) + 8.0;

        // Per-monitor telemetry cards
        self.renderer.draw_text(
            "显示器渲染管线状态",
            rect(x, y, x + w, y + 26.0),
            &self.renderer.font_heading,
            p.text_primary,
            false,
            false,
            true,
        );
        y += 32.0;

        for (i, m) in tele.monitors.iter().enumerate() {
            let mrc = rect(x, y, x + w, y + 84.0);
            self.renderer.fill_round_rect(mrc, 10.0, p.card_bg);
            self.renderer
                .stroke_round_rect(mrc, 10.0, p.card_border, 1.0);

            let badge_color = state_color(&p, &m.state);
            self.renderer.fill_circle(x + 20.0, y + 24.0, 5.0, badge_color);
            let head = format!(
                "显示器 {} ({}) — {}×{}  [{}]",
                i + 1,
                m.device_name,
                m.width,
                m.height,
                m.state
            );
            self.renderer.draw_text(
                &head,
                rect(x + 32.0, y + 12.0, x + w - 16.0, y + 34.0),
                &self.renderer.font_body_semi,
                p.text_primary,
                false,
                false,
                true,
            );

            let hw_label = if m.state == "Hibernated" || m.state == "NoVideo" {
                "已休眠/无视频"
            } else if m.hw_decode {
                "D3D11VA 硬件解码"
            } else {
                "软件解码（建议改用 H.264/HEVC 视频）"
            };
            let line2 = format!(
                "呈现路径: {}   ·   解码: {}   ·   实时帧率: {:.1} fps",
                m.render_path, hw_label, m.fps
            );
            self.renderer.draw_text(
                &line2,
                rect(x + 16.0, y + 38.0, x + w - 16.0, y + 58.0),
                &self.renderer.font_small,
                p.text_secondary,
                false,
                false,
                true,
            );

            let fname = if m.video_path.is_empty() {
                "未配置视频".to_string()
            } else {
                format!("片源 ({}×{}): {}", m.video_w, m.video_h, m.video_path)
            };
            self.renderer.draw_text(
                &fname,
                rect(x + 16.0, y + 58.0, x + w - 16.0, y + 76.0),
                &self.renderer.font_small,
                p.text_secondary,
                false,
                false,
                true,
            );
            y += 94.0;
        }

        // Action buttons
        y += 6.0;
        self.draw_button(
            rect(x, y, x + 190.0, y + 34.0),
            "重建桌面挂载层 (自愈测试)",
            false,
            Action::ReattachDesktop,
        );
        self.draw_button(
            rect(x + 202.0, y, x + 386.0, y + 34.0),
            "立即回收显存 / 内存 (Trim)",
            false,
            Action::TrimVram,
        );
        y += 44.0;
        y
    }

    fn draw_toggle_card(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        title: &str,
        desc: &str,
        on: bool,
        action: Action,
    ) -> f32 {
        let p = self.palette;
        let card = rect(x, y, x + w, y + 66.0);
        let hovered = pt_in_rect(self.mouse_x, self.mouse_y, card);
        self.renderer.fill_round_rect(
            card,
            10.0,
            if hovered { p.card_hover } else { p.card_bg },
        );
        self.renderer
            .stroke_round_rect(card, 10.0, p.card_border, 1.0);

        self.renderer.draw_text(
            title,
            rect(x + 16.0, y + 12.0, x + w - 82.0, y + 32.0),
            &self.renderer.font_body_semi,
            p.text_primary,
            false,
            false,
            true,
        );
        self.renderer.draw_text(
            desc,
            rect(x + 16.0, y + 34.0, x + w - 82.0, y + 54.0),
            &self.renderer.font_small,
            p.text_secondary,
            false,
            false,
            true,
        );

        // Fluent pill toggle switch
        let sw = rect(x + w - 62.0, y + 22.0, x + w - 18.0, y + 44.0);
        if on {
            self.renderer.fill_round_rect(sw, 11.0, p.accent);
            self.renderer
                .fill_circle(sw.right - 11.0, (sw.top + sw.bottom) * 0.5, 7.0, p.accent_text);
        } else {
            self.renderer.fill_round_rect(sw, 11.0, p.control_bg);
            self.renderer
                .stroke_round_rect(sw, 11.0, p.control_border, 1.2);
            self.renderer.fill_circle(
                sw.left + 11.0,
                (sw.top + sw.bottom) * 0.5,
                6.5,
                p.text_secondary,
            );
        }

        self.hits.push(HitRegion { rect: card, action });
        y + 76.0
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_segmented_card<T: Copy + PartialEq>(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        title: &str,
        desc: &str,
        options: &[(&str, T)],
        current: T,
        make_action: fn(T) -> Action,
    ) -> f32 {
        let p = self.palette;
        let card = rect(x, y, x + w, y + 96.0);
        self.renderer.fill_round_rect(card, 10.0, p.card_bg);
        self.renderer
            .stroke_round_rect(card, 10.0, p.card_border, 1.0);

        self.renderer.draw_text(
            title,
            rect(x + 16.0, y + 10.0, x + w - 16.0, y + 30.0),
            &self.renderer.font_body_semi,
            p.text_primary,
            false,
            false,
            true,
        );
        self.renderer.draw_text(
            desc,
            rect(x + 16.0, y + 30.0, x + w - 16.0, y + 48.0),
            &self.renderer.font_small,
            p.text_secondary,
            false,
            false,
            true,
        );

        let gap = 8.0;
        let n = options.len().max(1);
        let btn_w = ((w - 32.0 - gap * (n - 1) as f32) / n as f32).max(60.0);
        for (i, (label, val)) in options.iter().enumerate() {
            let bx = x + 16.0 + i as f32 * (btn_w + gap);
            let brc = rect(bx, y + 54.0, bx + btn_w, y + 84.0);
            let active = *val == current;
            let hovered = pt_in_rect(self.mouse_x, self.mouse_y, brc);

            if active {
                self.renderer.fill_round_rect(brc, 6.0, p.accent);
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
                    if hovered { p.card_hover } else { p.control_bg },
                );
                self.renderer
                    .stroke_round_rect(brc, 6.0, p.control_border, 1.0);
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

            self.hits.push(HitRegion {
                rect: brc,
                action: make_action(*val),
            });
        }

        y + 106.0
    }

    fn draw_button(&mut self, brc: D2D_RECT_F, label: &str, primary: bool, action: Action) {
        let p = self.palette;
        let hovered = pt_in_rect(self.mouse_x, self.mouse_y, brc);
        if primary {
            self.renderer.fill_round_rect(
                brc,
                7.0,
                if hovered { p.accent_hover } else { p.accent },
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
                7.0,
                if hovered { p.card_hover } else { p.control_bg },
            );
            self.renderer
                .stroke_round_rect(brc, 7.0, p.control_border, 1.0);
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
        self.renderer
            .draw_line(0.0, top, w, top, p.divider, 1.0);

        let (dot_color, left_text) = if let Some(ref t) = self.telemetry {
            let first_state = t
                .monitors
                .first()
                .map(|m| m.state.as_str())
                .unwrap_or("Idle");
            let first_path = t
                .monitors
                .first()
                .map(|m| m.render_path.as_str())
                .unwrap_or("Idle");
            (
                state_color(&p, first_state),
                format!(
                    "{}  ·  {}  ·  {}  ·  常驻 {:.1} MB",
                    first_state, t.adapter_name, first_path, t.working_set_mb
                ),
            )
        } else {
            (
                p.text_secondary,
                "后台守护进程未运行（关闭此窗口将释放 100% UI 内存）".to_string(),
            )
        };

        self.renderer
            .fill_circle(18.0, top + STATUS_BAR_H * 0.5, 4.0, dot_color);
        self.renderer.draw_text(
            &left_text,
            rect(30.0, top, w - 210.0, h),
            &self.renderer.font_small,
            p.text_secondary,
            false,
            false,
            true,
        );

        if let Some(ref toast) = self.toast {
            self.renderer.draw_text(
                toast,
                rect(w - 220.0, top, w - 14.0, h),
                &self.renderer.font_small,
                p.accent,
                false,
                true,
                true,
            );
        }
    }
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
                let mut cr = windows::Win32::Foundation::RECT::default();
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
                app.scroll_y = (app.scroll_y - delta * 0.45).clamp(0.0, app.max_scroll);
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
