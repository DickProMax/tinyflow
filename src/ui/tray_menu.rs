use std::cell::{Cell, RefCell};
use std::path::Path;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromPoint, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassExW, SetCursor, SetForegroundWindow,
    SetWindowPos, ShowWindow, TranslateMessage, HTCLIENT, IDC_ARROW, IDC_HAND, MSG, SWP_NOACTIVATE,
    SWP_NOZORDER, SWP_SHOWWINDOW, SW_SHOW, WA_INACTIVE, WM_ACTIVATE, WM_COMMAND, WM_DESTROY, WM_ERASEBKGND,
    WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR,
    WNDCLASSEXW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::config::{CustomThemeSpec, UiThemeStyle};
use crate::i18n::{tr, Lang};
use crate::install::APP_VERSION;
use crate::tray::{
    show_tray_context_menu, CMD_NEXT_WALL, CMD_OPEN_SETTINGS, CMD_PICK_VIDEO, CMD_QUIT,
    CMD_REATTACH, CMD_RECENT_BASE, CMD_RECENT_MAX, CMD_SCREENSAVER, CMD_TOGGLE_PAUSE,
    CMD_TRIM_VRAM,
};

use super::metrics::{R_CTRL, R_OVERLAY};
use super::renderer::D2DRenderer;
use super::theme::{rgba, ThemePalette};
use super::{estimate_text_width_dip, popover_bg_color, rect};

const TRAY_MENU_CLASS: PCWSTR = w!("TinyFlowThemedTrayMenuWnd");
const WM_MOUSELEAVE_MSG: u32 = 0x02A3;

const PAD_X: f32 = 6.0;
const PAD_Y: f32 = 6.0;
const HEADER_H: f32 = 28.0;
const ROW_H: f32 = 31.0;
const SUB_ROW_H: f32 = 26.0;
const SEP_H: f32 = 9.0;
const SHADOW_PAD: f32 = 6.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum TrayAction {
    Cmd(usize),
    ToggleRecent,
}

#[derive(Clone)]
struct MenuRow {
    label: String,
    action: Option<TrayAction>,
    primary: bool,
    danger: bool,
    checked: bool,
    is_sub: bool,
    chevron: Option<&'static str>,
}

struct TrayMenuState {
    hwnd: HWND,
    owner_hwnd: HWND,
    renderer: D2DRenderer,
    palette: ThemePalette,
    lang: Lang,
    is_paused: bool,
    library: Vec<String>,
    active_video: String,
    recent_expanded: bool,
    rows: Vec<MenuRow>,
    row_rects: Vec<D2D_RECT_F>,
    hovered: Option<usize>,
    tracking_leave: bool,
    anchor_px: POINT,
    work_rc: RECT,
    dpi: u32,
    width_dip: f32,
    height_dip: f32,
    selected_cmd: Option<usize>,
    closed: bool,
}

thread_local! {
    static TRAY_MENU_STATE: RefCell<Option<TrayMenuState>> = const { RefCell::new(None) };
    static TRAY_MENU_OPEN: Cell<bool> = const { Cell::new(false) };
}

fn build_menu_rows(
    lang: Lang,
    is_paused: bool,
    library: &[String],
    active_video: &str,
    recent_expanded: bool,
) -> Vec<MenuRow> {
    let s = tr(lang);
    let mut rows = Vec::with_capacity(16);

    rows.push(MenuRow {
        label: s.tray_open_settings.to_string(),
        action: Some(TrayAction::Cmd(CMD_OPEN_SETTINGS)),
        primary: true,
        danger: false,
        checked: false,
        is_sub: false,
        chevron: None,
    });
    rows.push(MenuRow {
        label: s.tray_pick_video.to_string(),
        action: Some(TrayAction::Cmd(CMD_PICK_VIDEO)),
        primary: false,
        danger: false,
        checked: false,
        is_sub: false,
        chevron: None,
    });

    let families = crate::player::transcode::fold_library_families(library, active_video, Default::default());
    if !families.is_empty() {
        rows.push(MenuRow {
            label: s.tray_recent.to_string(),
            action: Some(TrayAction::ToggleRecent),
            primary: false,
            danger: false,
            checked: false,
            is_sub: false,
            chevron: Some(if recent_expanded { "▾" } else { "▸" }),
        });
        if recent_expanded {
            for (i, fam) in families.iter().take(CMD_RECENT_MAX).enumerate() {
                let name = Path::new(&fam.display_path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&fam.display_path);
                rows.push(MenuRow {
                    label: name.to_string(),
                    action: Some(TrayAction::Cmd(CMD_RECENT_BASE + i)),
                    primary: false,
                    danger: false,
                    checked: fam.is_active,
                    is_sub: true,
                    chevron: None,
                });
            }
        }
    }

    if families.len() > 1 {
        rows.push(MenuRow {
            label: s.tray_next_wall.to_string(),
            action: Some(TrayAction::Cmd(CMD_NEXT_WALL)),
            primary: false,
            danger: false,
            checked: false,
            is_sub: false,
            chevron: None,
        });
    }

    // Separator
    rows.push(MenuRow {
        label: String::new(),
        action: None,
        primary: false,
        danger: false,
        checked: false,
        is_sub: false,
        chevron: None,
    });

    rows.push(MenuRow {
        label: if is_paused {
            s.tray_resume.to_string()
        } else {
            s.tray_pause.to_string()
        },
        action: Some(TrayAction::Cmd(CMD_TOGGLE_PAUSE)),
        primary: false,
        danger: false,
        checked: is_paused,
        is_sub: false,
        chevron: None,
    });
    if !active_video.is_empty() {
        rows.push(MenuRow {
            label: s.tray_screensaver.to_string(),
            action: Some(TrayAction::Cmd(CMD_SCREENSAVER)),
            primary: false,
            danger: false,
            checked: false,
            is_sub: false,
            chevron: None,
        });
    }
    rows.push(MenuRow {
        label: s.tray_reattach.to_string(),
        action: Some(TrayAction::Cmd(CMD_REATTACH)),
        primary: false,
        danger: false,
        checked: false,
        is_sub: false,
        chevron: None,
    });
    rows.push(MenuRow {
        label: s.tray_trim.to_string(),
        action: Some(TrayAction::Cmd(CMD_TRIM_VRAM)),
        primary: false,
        danger: false,
        checked: false,
        is_sub: false,
        chevron: None,
    });

    // Separator
    rows.push(MenuRow {
        label: String::new(),
        action: None,
        primary: false,
        danger: false,
        checked: false,
        is_sub: false,
        chevron: None,
    });

    rows.push(MenuRow {
        label: s.tray_quit.to_string(),
        action: Some(TrayAction::Cmd(CMD_QUIT)),
        primary: false,
        danger: true,
        checked: false,
        is_sub: false,
        chevron: None,
    });

    rows
}

fn measure_menu_dip(rows: &[MenuRow]) -> (f32, f32) {
    let mut max_w = 186.0f32;
    let mut inner_h = HEADER_H + SEP_H + PAD_Y * 2.0;
    for row in rows {
        if row.action.is_none() {
            inner_h += SEP_H;
        } else {
            let extra = if row.is_sub { 38.0 } else { 36.0 };
            let rw = (estimate_text_width_dip(&row.label) + extra + PAD_X * 2.0).clamp(186.0, 268.0);
            if rw > max_w {
                max_w = rw;
            }
            inner_h += if row.is_sub { SUB_ROW_H } else { ROW_H };
        }
    }
    (max_w + SHADOW_PAD * 2.0, inner_h + SHADOW_PAD * 2.0)
}

/// Computes the physical-pixel `(x, y)` top-left window position anchored cleanly above/beside
/// the cursor and strictly clamped inside the target monitor's taskbar-safe `work_rc`.
pub(crate) fn compute_tray_menu_origin(
    anchor_x: i32,
    anchor_y: i32,
    win_w_px: i32,
    win_h_px: i32,
    work_rc: RECT,
) -> (i32, i32) {
    let margin = 6;
    let min_x = work_rc.left + margin;
    let max_x = (work_rc.right - win_w_px - margin).max(min_x);
    let min_y = work_rc.top + margin;
    let max_y = (work_rc.bottom - win_h_px - margin).max(min_y);

    // Prefer opening left-aligned at cursor X (or shifted left if near right edge),
    // and upward above cursor Y (standard Windows taskbar tray convention).
    let raw_x = if anchor_x + win_w_px <= work_rc.right - margin {
        anchor_x
    } else {
        anchor_x - win_w_px
    };
    let raw_y = if anchor_y - win_h_px >= work_rc.top + margin {
        anchor_y - win_h_px
    } else {
        anchor_y
    };

    (raw_x.clamp(min_x, max_x), raw_y.clamp(min_y, max_y))
}

impl TrayMenuState {
    fn request_repaint(&self) {
        unsafe {
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    fn rebuild_layout_and_resize(&mut self) {
        self.rows = build_menu_rows(
            self.lang,
            self.is_paused,
            &self.library,
            &self.active_video,
            self.recent_expanded,
        );
        let (w_dip, h_dip) = measure_menu_dip(&self.rows);
        self.width_dip = w_dip;
        self.height_dip = h_dip;
        let scale = self.dpi as f32 / 96.0;
        let w_px = (w_dip * scale).ceil().max(64.0) as i32;
        let h_px = (h_dip * scale).ceil().max(64.0) as i32;
        let (wx, wy) = compute_tray_menu_origin(
            self.anchor_px.x,
            self.anchor_px.y,
            w_px,
            h_px,
            self.work_rc,
        );
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                wx,
                wy,
                w_px,
                h_px,
                SWP_NOZORDER | SWP_SHOWWINDOW | SWP_NOACTIVATE,
            );
        }
        let _ = self.renderer.resize(w_px as u32, h_px as u32, self.dpi as f32);
        self.hovered = None;
        self.request_repaint();
    }

    fn render(&mut self) {
        let p = self.palette;
        let s = tr(self.lang);
        let w = self.width_dip;
        let h = self.height_dip;

        let card = rect(SHADOW_PAD, SHADOW_PAD, w - SHADOW_PAD, h - SHADOW_PAD);

        self.renderer.begin_frame();

        // Soft layered elevation shadow (transparent outside via DirectComposition per-pixel alpha)
        self.renderer.fill_round_rect(
            rect(
                card.left - 1.0,
                card.top + 2.0,
                card.right + 1.0,
                card.bottom + 4.0,
            ),
            11.0,
            rgba(0, 0, 0, if p.dark { 0.44 } else { 0.16 }),
        );
        self.renderer.fill_round_rect(
            rect(card.left, card.top + 1.0, card.right, card.bottom + 2.0),
            10.0,
            rgba(0, 0, 0, if p.dark { 0.28 } else { 0.10 }),
        );

        // Main themed surface (matches TinyFlow card context menu & info popover WCAG AA contrast)
        let card_r = if p.ambient_waves { 10.0 } else { R_OVERLAY };
        self.renderer
            .fill_round_rect(card, card_r, popover_bg_color(&p));
        self.renderer.stroke_round_rect(
            card,
            card_r,
            if !p.ambient_waves {
                if p.dark {
                    rgba(255, 255, 255, 0.09)
                } else {
                    rgba(0, 0, 0, 0.08)
                }
            } else if p.dark {
                rgba(255, 255, 255, 0.14)
            } else {
                p.card_border
            },
            1.0,
        );

        // Signature top 3-stop theme accent bar (Warm / Ocean themes only)
        if p.ambient_waves {
            self.renderer.fill_round_rect_gradient(
                rect(card.left + 12.0, card.top, card.right - 12.0, card.top + 2.5),
                1.25,
                p.accent_start,
                p.accent_mid,
                p.accent_end,
            );
        }

        // Compact branded header row
        let hy = card.top + PAD_Y;
        self.renderer.fill_circle(
            card.left + 15.0,
            hy + HEADER_H * 0.5,
            4.0,
            if self.is_paused {
                p.status_paused
            } else {
                p.status_active
            },
        );
        self.renderer.draw_text(
            "TinyFlow",
            rect(
                card.left + 25.0,
                hy,
                card.right - 68.0,
                hy + HEADER_H,
            ),
            &self.renderer.font_body_semi,
            p.text_primary,
            false,
            false,
            true,
        );
        let badge_txt = if self.is_paused {
            s.btn_pause.to_string()
        } else {
            format!("v{}", APP_VERSION)
        };
        self.renderer.draw_text(
            &badge_txt,
            rect(
                card.right - 70.0,
                hy,
                card.right - 12.0,
                hy + HEADER_H,
            ),
            &self.renderer.font_caption,
            if p.ambient_waves {
                p.text_secondary
            } else {
                p.text_tertiary
            },
            false,
            true,
            true,
        );

        // Header divider
        let mut cy = hy + HEADER_H;
        self.renderer.draw_line(
            card.left + 10.0,
            cy + SEP_H * 0.5,
            card.right - 10.0,
            cy + SEP_H * 0.5,
            p.divider,
            1.0,
        );
        cy += SEP_H;

        self.row_rects.clear();
        for (idx, row) in self.rows.iter().enumerate() {
            if row.action.is_none() {
                self.renderer.draw_line(
                    card.left + 10.0,
                    cy + SEP_H * 0.5,
                    card.right - 10.0,
                    cy + SEP_H * 0.5,
                    p.divider,
                    1.0,
                );
                self.row_rects.push(D2D_RECT_F::default());
                cy += SEP_H;
                continue;
            }

            let rh = if row.is_sub { SUB_ROW_H } else { ROW_H };
            let rrc = rect(
                card.left + PAD_X,
                cy + 1.0,
                card.right - PAD_X,
                cy + rh - 1.0,
            );
            self.row_rects.push(rrc);

            let hov = self.hovered == Some(idx);
            let row_r = if p.ambient_waves { 6.0 } else { R_CTRL };
            let text_color = if row.danger {
                if hov {
                    self.renderer.fill_round_rect(
                        rrc,
                        row_r,
                        rgba(220, 38, 38, if p.dark { 0.24 } else { 0.13 }),
                    );
                    self.renderer
                        .stroke_round_rect(rrc, row_r, rgba(220, 38, 38, 0.45), 0.9);
                }
                p.danger
            } else if hov {
                if p.ambient_waves {
                    self.renderer.fill_round_rect_gradient(
                        rrc,
                        row_r,
                        p.accent_start,
                        p.accent_mid,
                        p.accent_end,
                    );
                    p.accent_text
                } else {
                    self.renderer.fill_round_rect(rrc, row_r, p.nav_hover);
                    p.text_primary
                }
            } else if row.is_sub {
                if row.checked {
                    p.accent
                } else {
                    p.text_secondary
                }
            } else {
                p.text_primary
            };

            let left_pad = if row.is_sub { 22.0 } else { 10.0 };
            if row.checked {
                let dot_x = rrc.left + if row.is_sub { 12.0 } else { 7.0 };
                let dot_col = if hov && p.ambient_waves {
                    p.accent_text
                } else {
                    p.accent
                };
                self.renderer
                    .fill_circle(dot_x, (rrc.top + rrc.bottom) * 0.5, 2.8, dot_col);
            }
            let text_l = if row.checked && !row.is_sub {
                rrc.left + 16.0
            } else {
                rrc.left + left_pad
            };
            let text_r = if row.chevron.is_some() {
                rrc.right - 22.0
            } else {
                rrc.right - 10.0
            };

            let font = if row.primary {
                &self.renderer.font_body_semi
            } else if row.is_sub {
                &self.renderer.font_caption
            } else {
                &self.renderer.font_small
            };
            self.renderer.draw_text(
                &row.label,
                rect(text_l, rrc.top, text_r, rrc.bottom),
                font,
                text_color,
                false,
                false,
                true,
            );

            if let Some(chev) = row.chevron {
                self.renderer.draw_text(
                    chev,
                    rect(rrc.right - 22.0, rrc.top, rrc.right - 6.0, rrc.bottom),
                    &self.renderer.font_caption,
                    if hov && p.ambient_waves {
                        p.accent_text
                    } else {
                        p.text_secondary
                    },
                    true,
                    false,
                    true,
                );
            }

            cy += rh;
        }

        let _ = self.renderer.end_frame();
    }

    fn hit_test(&self, dip_x: f32, dip_y: f32) -> Option<usize> {
        for (idx, r) in self.row_rects.iter().enumerate() {
            if self.rows[idx].action.is_some()
                && dip_x >= r.left
                && dip_x <= r.right
                && dip_y >= r.top
                && dip_y <= r.bottom
            {
                return Some(idx);
            }
        }
        None
    }

    fn activate_row(&mut self, idx: usize) {
        let Some(action) = self.rows.get(idx).and_then(|r| r.action) else {
            return;
        };
        match action {
            TrayAction::ToggleRecent => {
                self.recent_expanded = !self.recent_expanded;
                self.rebuild_layout_and_resize();
            }
            TrayAction::Cmd(cmd_id) => {
                self.selected_cmd = Some(cmd_id);
                self.close();
            }
        }
    }

    fn step_hover(&mut self, dir: i32) {
        let actionable: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r.action.map(|_| i))
            .collect();
        if actionable.is_empty() {
            return;
        }
        let next = match self.hovered.and_then(|cur| actionable.iter().position(|&i| i == cur)) {
            Some(pos) => {
                let len = actionable.len() as i32;
                actionable[((pos as i32 + dir).rem_euclid(len)) as usize]
            }
            None => {
                if dir > 0 {
                    actionable[0]
                } else {
                    *actionable.last().unwrap()
                }
            }
        };
        self.hovered = Some(next);
        self.request_repaint();
    }

    fn close(&mut self) {
        if !self.closed {
            self.closed = true;
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

/// Displays a Direct2D/DirectComposition glassmorphic tray popup menu styled identically to
/// TinyFlow's active theme (Warm / Ocean / Win11 Default, Light & Dark). On item selection,
/// posts `WM_COMMAND` with the chosen command ID to `owner_hwnd` and releases 100% of GPU/UI
/// memory upon dismissal. Falls back cleanly to Win32 `TrackPopupMenu` if D2D init fails.
pub fn show_themed_tray_menu(
    owner_hwnd: HWND,
    lang: Lang,
    ui_theme: UiThemeStyle,
    custom_theme: CustomThemeSpec,
    is_paused: bool,
    library: &[String],
    active_video: &str,
) {
    let already_open = TRAY_MENU_OPEN.with(|f| {
        if f.get() {
            true
        } else {
            f.set(true);
            false
        }
    });
    if already_open {
        return;
    }

    struct OpenGuard;
    impl Drop for OpenGuard {
        fn drop(&mut self) {
            TRAY_MENU_OPEN.with(|f| f.set(false));
        }
    }
    let _guard = OpenGuard;

    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(tray_menu_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: TRAY_MENU_CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work_rc = if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            }
        };
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        let dpi = dpi_x.max(96);

        let rows = build_menu_rows(lang, is_paused, library, active_video, false);
        let (w_dip, h_dip) = measure_menu_dip(&rows);
        let scale = dpi as f32 / 96.0;
        let w_px = (w_dip * scale).ceil().max(64.0) as i32;
        let h_px = (h_dip * scale).ceil().max(64.0) as i32;
        let (wx, wy) = compute_tray_menu_origin(pt.x, pt.y, w_px, h_px, work_rc);

        let ex_style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP;
        let Ok(hwnd) = CreateWindowExW(
            ex_style,
            TRAY_MENU_CLASS,
            w!("TinyFlow Tray Menu"),
            WS_POPUP,
            wx,
            wy,
            w_px,
            h_px,
            owner_hwnd,
            None,
            hinst,
            None,
        ) else {
            show_tray_context_menu(owner_hwnd, lang, is_paused, library, active_video);
            return;
        };

        let eff_dpi = GetDpiForWindow(hwnd).max(dpi);
        let Ok(renderer) = D2DRenderer::new(hwnd, w_px as u32, h_px as u32, eff_dpi as f32, lang)
        else {
            let _ = DestroyWindow(hwnd);
            show_tray_context_menu(owner_hwnd, lang, is_paused, library, active_video);
            return;
        };

        let palette = ThemePalette::from_config(ui_theme, custom_theme);
        let mut state = TrayMenuState {
            hwnd,
            owner_hwnd,
            renderer,
            palette,
            lang,
            is_paused,
            library: library.to_vec(),
            active_video: active_video.to_string(),
            recent_expanded: false,
            rows,
            row_rects: Vec::new(),
            hovered: None,
            tracking_leave: false,
            anchor_px: pt,
            work_rc,
            dpi: eff_dpi,
            width_dip: w_dip,
            height_dip: h_dip,
            selected_cmd: None,
            closed: false,
        };
        state.render();

        TRAY_MENU_STATE.with(|cell| {
            *cell.borrow_mut() = Some(state);
        });

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);

        let mut msg = MSG::default();
        let mut pending_quit: Option<i32> = None;
        loop {
            let still_open = TRAY_MENU_STATE.with(|c| c.borrow().as_ref().is_some_and(|s| !s.closed));
            if !still_open {
                break;
            }
            let r = GetMessageW(&mut msg, None, 0, 0).0;
            if r <= 0 {
                if r == 0 {
                    pending_quit = Some(msg.wParam.0 as i32);
                }
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let (selected_cmd, owner) = TRAY_MENU_STATE.with(|cell| {
            if let Some(st) = cell.borrow_mut().take() {
                if !st.closed {
                    let _ = DestroyWindow(st.hwnd);
                }
                (st.selected_cmd, st.owner_hwnd)
            } else {
                (None, owner_hwnd)
            }
        });

        if let Some(code) = pending_quit {
            PostQuitMessage(code);
        } else if let Some(cmd_id) = selected_cmd {
            let _ = PostMessageW(owner, WM_COMMAND, WPARAM(cmd_id), LPARAM(0));
        }
    }
}

unsafe extern "system" fn tray_menu_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let handled = TRAY_MENU_STATE.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            return false;
        };
        let Some(st) = borrow.as_mut() else {
            return false;
        };
        if st.hwnd != hwnd {
            return false;
        }
        match msg {
            WM_ERASEBKGND => true,
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let _ = BeginPaint(hwnd, &mut ps);
                st.render();
                let _ = EndPaint(hwnd, &ps);
                true
            }
            WM_SETCURSOR => {
                if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                    let cid = if st.hovered.is_some() {
                        IDC_HAND
                    } else {
                        IDC_ARROW
                    };
                    if let Ok(cur) = LoadCursorW(None, cid) {
                        SetCursor(cur);
                    }
                    true
                } else {
                    false
                }
            }
            WM_MOUSEMOVE => {
                if !st.tracking_leave {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    if TrackMouseEvent(&mut tme).is_ok() {
                        st.tracking_leave = true;
                    }
                }
                let px = (lparam.0 & 0xFFFF) as i16 as f32;
                let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                let scale = 96.0 / st.dpi as f32;
                let next = st.hit_test(px * scale, py * scale);
                if next != st.hovered {
                    st.hovered = next;
                    st.request_repaint();
                }
                true
            }
            WM_MOUSELEAVE_MSG => {
                st.tracking_leave = false;
                if st.hovered.take().is_some() {
                    st.request_repaint();
                }
                true
            }
            WM_LBUTTONUP | WM_RBUTTONUP => {
                let px = (lparam.0 & 0xFFFF) as i16 as f32;
                let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                let scale = 96.0 / st.dpi as f32;
                if let Some(idx) = st.hit_test(px * scale, py * scale) {
                    st.activate_row(idx);
                }
                true
            }
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                if vk == VK_ESCAPE.0 {
                    st.close();
                    true
                } else if vk == VK_DOWN.0 {
                    st.step_hover(1);
                    true
                } else if vk == VK_UP.0 {
                    st.step_hover(-1);
                    true
                } else if vk == VK_RETURN.0 {
                    if let Some(idx) = st.hovered {
                        st.activate_row(idx);
                    }
                    true
                } else {
                    false
                }
            }
            WM_ACTIVATE => {
                if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                    st.close();
                }
                true
            }
            WM_KILLFOCUS => {
                st.close();
                true
            }
            WM_DESTROY => {
                st.closed = true;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_menu_origin_stays_above_taskbar_and_inside_work_area() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1392,
        };
        // Bottom-right taskbar tray click (x=2480, y=1415): opens left & upward strictly inside work_rc.
        let (x, y) = compute_tray_menu_origin(2480, 1415, 240, 320, work);
        assert!(x >= work.left + 6 && x + 240 <= work.right - 6);
        assert!(y >= work.top + 6 && y + 320 <= work.bottom - 6);

        // Top-left click falls back downward cleanly without clipping above top edge.
        let (x2, y2) = compute_tray_menu_origin(20, 20, 240, 320, work);
        assert!(x2 >= work.left + 6);
        assert!(y2 >= work.top + 6 && y2 + 320 <= work.bottom - 6);
    }
}
