use super::*;

const TIMER_LIBRARY_SCROLL: usize = 106;

fn scroll_dragged_library(view: &mut ScrollDragState, x: f32, y: f32) -> bool {
    let Some(drag) = view.drag_wallpaper.as_mut().filter(|drag| drag.active) else {
        return false;
    };
    if !in_library_viewport(&view.library_items, view.body_bounds, x, y) {
        return false;
    }
    let (top, bottom) = view.body_bounds;
    let step = if y < top + 28.0 {
        -16.0
    } else if y > bottom - 28.0 {
        16.0
    } else {
        return false;
    };
    let previous = view.scroll_y;
    view.scroll_y = (previous + step).clamp(0.0, view.max_scroll);
    let delta = view.scroll_y - previous;
    if delta == 0.0 {
        return false;
    }
    // The mouse can be released before the next paint rebuilds the visible rows.
    for item in &mut view.library_items {
        item.rect.top -= delta;
        item.rect.bottom -= delta;
    }
    drag.target_idx = compute_drag_target_index(&view.library_items, view.body_bounds, x, y)
        .unwrap_or(drag.source_idx);
    true
}

pub(super) unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCALCSIZE && wparam.0 != 0 && lparam.0 != 0 {
        let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
        if IsZoomed(hwnd).as_bool() {
            let hmon = MonitorFromRect(&params.rgrc[0], MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                params.rgrc[0] = clamp_maximized_client_rect(params.rgrc[0], mi.rcWork);
                return LRESULT(0);
            }
            let dpi = GetDpiForWindow(hwnd).max(96);
            let pad = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
            let fx = GetSystemMetricsForDpi(SM_CXFRAME, dpi) + pad;
            let fy = GetSystemMetricsForDpi(SM_CYFRAME, dpi) + pad;
            params.rgrc[0].left += fx;
            params.rgrc[0].right -= fx;
            params.rgrc[0].top += fy;
            params.rgrc[0].bottom -= fy;
        } else {
            let dpi = GetDpiForWindow(hwnd).max(96);
            let pad = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
            let fx = GetSystemMetricsForDpi(SM_CXFRAME, dpi) + pad;
            let fy = GetSystemMetricsForDpi(SM_CYFRAME, dpi) + pad;
            params.rgrc[0].left += fx;
            params.rgrc[0].right -= fx;
            params.rgrc[0].bottom -= fy;
        }
        return LRESULT(0);
    }

    if msg == WM_NCHITTEST {
        let screen_x = (lparam.0 & 0xFFFF) as i16 as i32;
        let screen_y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
        let mut pt = POINT {
            x: screen_x,
            y: screen_y,
        };
        if ScreenToClient(hwnd, &mut pt).as_bool() {
            let mut cr = RECT::default();
            let _ = GetClientRect(hwnd, &mut cr);
            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            let scale = 96.0 / dpi;
            let x_dip = pt.x as f32 * scale;
            let y_dip = pt.y as f32 * scale;
            let w_dip = (cr.right - cr.left) as f32 * scale;
            let h_dip = (cr.bottom - cr.top) as f32 * scale;
            let has_modal = SETTINGS_APP.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|b| {
                        b.as_ref()
                            .map(|app| app.overlays.star_prompt_open || app.overlays.card_menu.is_some())
                    })
                    .unwrap_or(false)
            });
            let ht = classify_window_hit_test(
                x_dip,
                y_dip,
                w_dip,
                h_dip,
                IsZoomed(hwnd).as_bool(),
                has_modal,
            );
            return LRESULT(ht as isize);
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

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
            let (max_pos, max_size) = compute_maximized_minmax_info(mi.rcWork, mi.rcMonitor);
            mmi.ptMaxPosition = max_pos;
            mmi.ptMaxSize = max_size;
            min_w = min_w.min((max_size.x - 24).max(480));
            min_h = min_h.min((max_size.y - 24).max(360));
        }
        mmi.ptMinTrackSize.x = min_w;
        mmi.ptMinTrackSize.y = min_h;
        return LRESULT(0);
    }

    if msg == WM_NCLBUTTONDBLCLK && (wparam.0 as u32) == HTCAPTION {
        let cmd = if IsZoomed(hwnd).as_bool() {
            SW_RESTORE
        } else {
            SW_MAXIMIZE
        };
        let _ = ShowWindow(hwnd, cmd);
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
                if !IsIconic(hwnd).as_bool() {
                    app.render();
                }
                let _ = EndPaint(hwnd, &ps);
                true
            }
            WM_SIZE => {
                let w = (lparam.0 & 0xFFFF) as u32;
                let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
                if IsIconic(hwnd).as_bool() {
                    app.thumbs.prune(&[]);
                    app.renderer.prune_thumbnails(&[], BRAND_ICON_KEY);
                } else if w > 0 && h > 0 {
                    // Reopening the settings window cancels a pending close.
                    app.jobs.close_after_work = false;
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
                app.palette = ThemePalette::from_config(app.config.ui_theme, app.config.custom_theme);
                apply_win11_mica(hwnd, app.palette.dark);
                app.request_repaint();
                true
            }
            WM_SETCURSOR => {
                if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                    let over_cover_input = app
                        .cover.input_rect
                        .is_some_and(|rc| pt_in_rect(app.mouse_x, app.mouse_y, rc));
                    let over_custom_input = app
                        .custom_theme.accent_rect
                        .is_some_and(|rc| pt_in_rect(app.mouse_x, app.mouse_y, rc))
                        || app
                            .custom_theme.surface_rect
                            .is_some_and(|rc| pt_in_rect(app.mouse_x, app.mouse_y, rc));
                    let over_cover_box = app
                        .cover.preview
                        .is_some_and(|cp| pt_in_rect(app.mouse_x, app.mouse_y, cp.vid_rect));
                    let over_any_slider = app.slider_at(app.mouse_x, app.mouse_y).is_some();
                    let over_caption_btn =
                        app.mouse_y >= 0.0 && app.mouse_y < H_TITLEBAR;
                    let cursor_id = if over_cover_input || over_custom_input {
                        IDC_IBEAM
                    } else if !over_caption_btn
                        && (app.last_hover_idx.is_some()
                            || app.viewport.scrollbar_hovered
                            || app.viewport.dragging_scrollbar
                            || app.viewport.drag_wallpaper.is_some()
                            || app.cover.dragging
                            || over_cover_box
                            || app.sliders.active.is_some()
                            || over_any_slider)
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
                let moved = (app.mouse_x, app.mouse_y) != (px * scale, py * scale);
                app.mouse_x = px * scale;
                app.mouse_y = py * scale;

                if app.viewport.dragging_scrollbar {
                    if let Some(sb) = app.viewport.scrollbar {
                        let track_h = sb.track_rect.bottom - sb.track_rect.top;
                        let new_scroll = compute_scroll_from_drag(
                            app.mouse_y,
                            sb.track_rect.top,
                            track_h,
                            sb.thumb_h,
                            app.viewport.drag_grab_offset,
                            app.viewport.max_scroll,
                        );
                        if (new_scroll - app.viewport.scroll_y).abs() > 0.25 {
                            app.viewport.scroll_y = new_scroll;
                            app.overlays.active_info = None;
                            app.request_repaint();
                        }
                    }
                    return (true, None);
                }

                if let Some(sid) = app.sliders.active {
                    if let Some(sl) = app.slider_geom(sid) {
                        let frac = compute_slider_frac_from_x(
                            app.mouse_x - app.sliders.drag_grab_dx,
                            sl.track_left,
                            sl.track_right,
                        );
                        let cur_step = app.slider_step(sid);
                        let new_step =
                            compute_slider_step_with_hysteresis(frac, sl.min, sl.max, cur_step);
                        let frac_moved = app
                            .sliders.drag_frac
                            .is_none_or(|prev| (prev - frac).abs() > 0.0005);
                        app.sliders.drag_frac = Some(frac);
                        let val_changed = app.apply_slider_step(sid, new_step);
                        if val_changed || frac_moved {
                            app.request_repaint();
                        }
                    }
                    return (true, None);
                }

                if app.cover.dragging {
                    if let Some(cp) = app.cover.preview {
                        if !app.config.video_path.is_empty() {
                            let new_off = if cp.has_vert_crop {
                                compute_cover_offset_y_from_drag(
                                    app.mouse_y,
                                    cp.vid_rect,
                                    cp.crop_rect,
                                    app.cover.drag_grab,
                                )
                            } else {
                                compute_cover_offset_from_drag(
                                    app.mouse_x,
                                    cp.vid_rect,
                                    cp.crop_rect,
                                    app.cover.drag_grab,
                                    cp.has_horiz_crop,
                                )
                            };
                            if new_off != app.active_cover_offset() {
                                app.set_active_cover_offset(new_off);
                                app.push_cover_offset_live(false);
                                app.request_repaint();
                            }
                        }
                    }
                    return (true, None);
                }

                if let Some(ref mut drag) = app.viewport.drag_wallpaper {
                    let dx = app.mouse_x - drag.start_x;
                    let dy = app.mouse_y - drag.start_y;
                    if !drag.active && (dx * dx + dy * dy) >= 36.0 {
                        drag.active = true;
                        app.overlays.active_info = None;
                        if app.viewport.max_scroll > 0.0 {
                            let _ = SetTimer(hwnd, TIMER_LIBRARY_SCROLL, 32, None);
                        }
                    }
                    if drag.active {
                        drag.target_idx = compute_drag_target_index(
                            &app.viewport.library_items,
                            app.viewport.body_bounds,
                            app.mouse_x,
                            app.mouse_y,
                        )
                        .unwrap_or(drag.source_idx);
                        app.request_repaint();
                    }
                    return (true, None);
                }

                let mut info_dismissed = false;
                if let Some((_, cx, cy)) = app.overlays.active_info {
                    // Matches the ±10 DIP click hitbox with a small comfort margin.
                    if (app.mouse_x - cx).abs() > 11.5 || (app.mouse_y - cy).abs() > 11.5 {
                        app.overlays.active_info = None;
                        info_dismissed = true;
                    }
                }
                let star_open = app.overlays.star_prompt_open;
                let menu_open = app.overlays.card_menu.is_some();
                if let Some(menu) = &mut app.overlays.card_menu {
                    if moved && menu.selected.take().is_some() {
                        app.request_repaint();
                    }
                }
                let sb_hov = !star_open
                    && !menu_open
                    && app
                        .viewport.scrollbar
                        .is_some_and(|sb| pt_in_rect(app.mouse_x, app.mouse_y, sb.track_rect));
                let sb_changed = sb_hov != app.viewport.scrollbar_hovered;
                app.viewport.scrollbar_hovered = sb_hov;
                let (vp_top, vp_bottom) = app.viewport.body_bounds;
                let sl_hov = if !star_open
                    && !menu_open
                    && !sb_hov
                    && app.mouse_y >= vp_top
                    && app.mouse_y <= vp_bottom
                {
                    app.slider_at(app.mouse_x, app.mouse_y)
                } else {
                    None
                };
                let sl_changed = sl_hov != app.sliders.hovered;
                app.sliders.hovered = sl_hov;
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
                if hover_changed || info_dismissed || sb_changed || sl_changed {
                    app.request_repaint();
                }
                true
            }
            WM_MOUSELEAVE_MSG => {
                app.tracking_mouse_leave = false;
                if let Some(drag) = &mut app.viewport.drag_wallpaper {
                    drag.target_idx = drag.source_idx;
                }
                let had_state = app.last_hover_idx.is_some()
                    || app.mouse_down
                    || app.overlays.active_info.is_some()
                    || app.viewport.scrollbar_hovered
                    || app.sliders.hovered.is_some()
                    || app.mouse_x >= 0.0;
                app.mouse_x = -1.0;
                app.mouse_y = -1.0;
                app.mouse_down = false;
                app.last_hover_idx = None;
                app.viewport.scrollbar_hovered = false;
                app.sliders.hovered = None;
                app.overlays.active_info = None;
                if had_state {
                    app.request_repaint();
                }
                true
            }
            WM_ACTIVATE => {
                if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                    app.commit_cover_input();
                    app.commit_custom_color_input();
                    app.push_cover_offset_live(true);
                    let had_state = app.overlays.active_info.is_some()
                        || app.mouse_down
                        || app.overlays.card_menu.is_some()
                        || app.last_hover_idx.is_some()
                        || app.viewport.scrollbar_hovered
                        || app.sliders.hovered.is_some()
                        || app.viewport.dragging_scrollbar
                        || app.cover.dragging
                        || app.sliders.active.is_some()
                        || app.viewport.drag_wallpaper.is_some();
                    if app.viewport.dragging_scrollbar
                        || app.cover.dragging
                        || app.sliders.active.is_some()
                        || app.viewport.drag_wallpaper.is_some()
                    {
                        let commit_sl = app.sliders.active.is_some_and(|sid| {
                            app.slider_raw_value(sid) != app.sliders.drag_start_val
                        });
                        app.viewport.dragging_scrollbar = false;
                        app.cover.dragging = false;
                        app.sliders.active = None;
                        app.sliders.drag_frac = None;
                        app.viewport.drag_wallpaper = None;
                        let _ = ReleaseCapture();
                        if commit_sl {
                            let s = tr(app.lang);
                            app.save_and_reload(s.toast_saved);
                        }
                    }
                    app.overlays.active_info = None;
                    app.overlays.card_menu = None;
                    app.last_hover_idx = None;
                    app.viewport.scrollbar_hovered = false;
                    app.sliders.hovered = None;
                    app.mouse_x = -1.0;
                    app.mouse_y = -1.0;
                    app.mouse_down = false;
                    app.tracking_mouse_leave = false;
                    app.anims.nav_pill = None;
                    app.anims.toggles.clear();
                    if app.anims.timer_active {
                        let _ = KillTimer(hwnd, TIMER_UI_ANIM);
                        app.anims.timer_active = false;
                    }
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
                app.mouse_down = true;
                app.request_repaint();
                if !app.overlays.star_prompt_open && app.overlays.card_menu.is_none() {
                    if let Some(sb) = app.viewport.scrollbar {
                        if pt_in_rect(app.mouse_x, app.mouse_y, sb.track_rect) {
                            app.overlays.active_info = None;
                            app.viewport.dragging_scrollbar = true;
                            let on_thumb = app.mouse_y >= sb.thumb_top
                                && app.mouse_y <= sb.thumb_top + sb.thumb_h;
                            if on_thumb {
                                app.viewport.drag_grab_offset = app.mouse_y - sb.thumb_top;
                            } else {
                                // Clicked on empty track: jump thumb center immediately to pointer & drag.
                                app.viewport.drag_grab_offset = sb.thumb_h * 0.5;
                                let track_h = sb.track_rect.bottom - sb.track_rect.top;
                                app.viewport.scroll_y = compute_scroll_from_drag(
                                    app.mouse_y,
                                    sb.track_rect.top,
                                    track_h,
                                    sb.thumb_h,
                                    app.viewport.drag_grab_offset,
                                    app.viewport.max_scroll,
                                );
                            }
                            let _ = SetCapture(hwnd);
                            app.request_repaint();
                            return (true, None);
                        }
                    }

                    // Clicking inside the numeric `X [ 50 ] %` coordinate input focuses it for direct typing.
                    if let Some(in_rc) = app.cover.input_rect {
                        let (vp_top, vp_bottom) = app.viewport.body_bounds;
                        if app.mouse_y >= vp_top
                            && app.mouse_y <= vp_bottom
                            && pt_in_rect(app.mouse_x, app.mouse_y, in_rc)
                        {
                            app.focus_cover_input();
                            return (true, None);
                        }
                    }
                    if app.cover.input_focused {
                        app.commit_cover_input();
                    }

                    // Clicking inside either Custom Theme `#RRGGBB` input focuses it for typing/pasting.
                    {
                        let (vp_top, vp_bottom) = app.viewport.body_bounds;
                        if app.mouse_y >= vp_top && app.mouse_y <= vp_bottom {
                            if let Some(acc_rc) = app.custom_theme.accent_rect {
                                if pt_in_rect(app.mouse_x, app.mouse_y, acc_rc) {
                                    app.focus_custom_color_input(CustomColorField::Accent);
                                    return (true, None);
                                }
                            }
                            if let Some(surf_rc) = app.custom_theme.surface_rect {
                                if pt_in_rect(app.mouse_x, app.mouse_y, surf_rc) {
                                    app.focus_custom_color_input(CustomColorField::Surface);
                                    return (true, None);
                                }
                            }
                        }
                    }
                    if app.custom_theme.input_focused.is_some() {
                        app.commit_custom_color_input();
                    }

                    // Clicking or dragging any Playback Fluent slider (screensaver idle / bitrate ratio).
                    {
                        let (vp_top, vp_bottom) = app.viewport.body_bounds;
                        if app.mouse_y >= vp_top && app.mouse_y <= vp_bottom {
                            if let Some(sid) = app.slider_at(app.mouse_x, app.mouse_y) {
                                if let Some(sl) = app.slider_geom(sid) {
                                    app.overlays.active_info = None;
                                    app.sliders.active = Some(sid);
                                    app.sliders.drag_start_val = app.slider_raw_value(sid);
                                    let cur_step = app.slider_step(sid);
                                    let span = sl.max.saturating_sub(sl.min).max(1) as f32;
                                    let cur_frac = ((cur_step.saturating_sub(sl.min)) as f32
                                        / span)
                                        .clamp(0.0, 1.0);
                                    let thumb_x =
                                        sl.track_left + cur_frac * (sl.track_right - sl.track_left);
                                    if (app.mouse_x - thumb_x).abs() <= 10.0 {
                                        app.sliders.drag_grab_dx = app.mouse_x - thumb_x;
                                        app.sliders.drag_frac = Some(cur_frac);
                                    } else {
                                        app.sliders.drag_grab_dx = 0.0;
                                        let frac = compute_slider_frac_from_x(
                                            app.mouse_x,
                                            sl.track_left,
                                            sl.track_right,
                                        );
                                        app.sliders.drag_frac = Some(frac);
                                        let step = compute_slider_value_from_x(
                                            app.mouse_x,
                                            sl.track_left,
                                            sl.track_right,
                                            sl.min,
                                            sl.max,
                                        );
                                        let _ = app.apply_slider_step(sid, step);
                                    }
                                    let _ = SetCapture(hwnd);
                                    app.request_repaint();
                                    return (true, None);
                                }
                            }
                        }
                    }

                    // Dragging inside the Cover visual framing preview box pans Cover framing live.
                    if let Some(cp) = app.cover.preview {
                        let (vp_top, vp_bottom) = app.viewport.body_bounds;
                        if app.mouse_y >= vp_top
                            && app.mouse_y <= vp_bottom
                            && pt_in_rect(app.mouse_x, app.mouse_y, cp.vid_rect)
                        {
                            app.overlays.active_info = None;
                            app.cover.initial_offset = app.active_cover_offset();
                            app.cover.dragging = true;
                            if cp.has_vert_crop {
                                let crop_h = cp.crop_rect.bottom - cp.crop_rect.top;
                                app.cover.drag_grab = if pt_in_rect(app.mouse_x, app.mouse_y, cp.crop_rect) {
                                    app.mouse_y - cp.crop_rect.top
                                } else {
                                    crop_h * 0.5
                                };
                            } else {
                                let crop_w = cp.crop_rect.right - cp.crop_rect.left;
                                app.cover.drag_grab = if cp.has_horiz_crop
                                    && pt_in_rect(app.mouse_x, app.mouse_y, cp.crop_rect)
                                {
                                    app.mouse_x - cp.crop_rect.left
                                } else {
                                    crop_w * 0.5
                                };
                            }
                            if !app.config.video_path.is_empty() {
                                let new_off = if cp.has_vert_crop {
                                    compute_cover_offset_y_from_drag(
                                        app.mouse_y,
                                        cp.vid_rect,
                                        cp.crop_rect,
                                        app.cover.drag_grab,
                                    )
                                } else {
                                    compute_cover_offset_from_drag(
                                        app.mouse_x,
                                        cp.vid_rect,
                                        cp.crop_rect,
                                        app.cover.drag_grab,
                                        cp.has_horiz_crop,
                                    )
                                };
                                if new_off != app.active_cover_offset() {
                                    app.set_active_cover_offset(new_off);
                                    app.push_cover_offset_live(false);
                                }
                            }
                            if app.cover.dragging {
                                let _ = SetCapture(hwnd);
                            }
                            app.request_repaint();
                            return (true, None);
                        }
                    }

                    // Arm click-vs-drag reorder when pressing on a wallpaper card/row body
                    // (skipping child action buttons like Remove `×`, `⋯`, or Group pill).
                    if app.tab == Tab::Wallpapers && app.config.library.len() > 1 {
                        let (vp_top, vp_bottom) = app.viewport.body_bounds;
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
                                    .viewport.library_items
                                    .iter()
                                    .find(|it| pt_in_rect(app.mouse_x, app.mouse_y, it.rect))
                                    .cloned()
                                {
                                    app.viewport.drag_wallpaper = Some(LibraryDragState {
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
                let was_down = app.mouse_down;
                app.mouse_down = false;
                if app.viewport.dragging_scrollbar {
                    app.viewport.dragging_scrollbar = false;
                    let _ = ReleaseCapture();
                    app.request_repaint();
                } else if app.cover.dragging {
                    app.cover.dragging = false;
                    let _ = ReleaseCapture();
                    app.push_cover_offset_live(true);
                    app.request_repaint();
                } else if let Some(sid) = app.sliders.active.take() {
                    app.sliders.drag_frac = None;
                    let _ = ReleaseCapture();
                    if app.slider_raw_value(sid) != app.sliders.drag_start_val {
                        let s = tr(app.lang);
                        app.save_and_reload(s.toast_saved);
                    } else {
                        app.request_repaint();
                    }
                } else if let Some(drag) = app.viewport.drag_wallpaper.take() {
                    let _ = ReleaseCapture();
                    let _ = KillTimer(hwnd, TIMER_LIBRARY_SCROLL);
                    let target = compute_drag_target_index(
                        &app.viewport.library_items,
                        app.viewport.body_bounds,
                        app.mouse_x,
                        app.mouse_y,
                    );
                    if drag.active {
                        if let Some(to) = target {
                            app.commit_wallpaper_reorder(drag.source_idx, to, &drag.path);
                        }
                        app.request_repaint();
                    } else if target == Some(drag.source_idx)
                        && app.viewport.library_items.iter().any(|item| {
                            item.path == drag.path && pt_in_rect(app.mouse_x, app.mouse_y, item.rect)
                        })
                    {
                        deferred_task = app.handle_click();
                    }
                } else if was_down {
                    app.request_repaint();
                }
                true
            }
            WM_RBUTTONUP => {
                if app.overlays.star_prompt_open {
                    return (true, None);
                }
                if app.overlays.card_menu.take().is_some() {
                    app.request_repaint();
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
                        app.open_card_context_menu(path, app.mouse_x, app.mouse_y);
                    }
                }
                true
            }
            WM_CAPTURECHANGED => {
                let was_down = app.mouse_down;
                app.mouse_down = false;
                if app.cover.dragging {
                    app.push_cover_offset_live(true);
                }
                if app.viewport.dragging_scrollbar
                    || app.cover.dragging
                    || app.sliders.active.is_some()
                    || app.viewport.drag_wallpaper.is_some()
                {
                    let commit_sl = app.sliders.active.is_some_and(|sid| {
                        app.slider_raw_value(sid) != app.sliders.drag_start_val
                    });
                    app.viewport.dragging_scrollbar = false;
                    app.cover.dragging = false;
                    app.sliders.active = None;
                    app.sliders.drag_frac = None;
                    app.viewport.drag_wallpaper = None;
                    if commit_sl {
                        let s = tr(app.lang);
                        app.save_and_reload(s.toast_saved);
                    } else {
                        app.request_repaint();
                    }
                } else if was_down {
                    app.request_repaint();
                }
                true
            }
            WM_CHAR => {
                if app.overlays.star_prompt_open || app.overlays.card_menu.is_some() {
                    return (true, None);
                }
                if app.cover.input_focused {
                    let ch = (wparam.0 & 0xFFFF) as u32;
                    if let Some(c) = char::from_u32(ch) {
                        if c.is_ascii_digit() {
                            if app.cover.input_replace_on_type {
                                app.cover.input_buf.clear();
                                app.cover.input_replace_on_type = false;
                            }
                            if app.cover.input_buf.len() < 3 {
                                app.cover.input_buf.push(c);
                            }
                            let cur = app.active_cover_offset();
                            let val = parse_cover_coord_input(&app.cover.input_buf, cur);
                            if app.cover.input_buf.parse::<u32>().is_ok_and(|n| n > 100) {
                                app.cover.input_buf = "100".to_string();
                            }
                            if !app.config.video_path.is_empty() && val != cur {
                                app.set_active_cover_offset(val);
                                app.push_cover_offset_live(false);
                            }
                            app.request_repaint();
                        }
                    }
                    true
                } else if let Some(field) = app.custom_theme.input_focused {
                    let ch = (wparam.0 & 0xFFFF) as u32;
                    if let Some(c) = char::from_u32(ch) {
                        if c.is_ascii_hexdigit() {
                            if app.custom_theme.input_replace_on_type {
                                app.custom_theme.input_buf.clear();
                                app.custom_theme.input_replace_on_type = false;
                            }
                            if app.custom_theme.input_buf.len() < 6 {
                                app.custom_theme.input_buf.push(c.to_ascii_uppercase());
                            }
                            if let Some(rgb) = parse_hex_rgb(&app.custom_theme.input_buf) {
                                if app.custom_theme.input_buf.len() == 6 {
                                    match field {
                                        CustomColorField::Accent => {
                                            app.config.custom_theme.accent_rgb = rgb;
                                        }
                                        CustomColorField::Surface => {
                                            app.config.custom_theme.surface_rgb = rgb;
                                        }
                                    }
                                    app.apply_theme_live();
                                }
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
                if app.overlays.star_prompt_open {
                    if vk == VK_ESCAPE.0 {
                        app.handle_star_modal_action(Action::StarPromptLater);
                    }
                    return (true, None);
                }
                if app.overlays.card_menu.is_some() {
                    app.handle_menu_key(vk, lparam.0 & (1 << 30) != 0);
                    return (true, None);
                }
                if let Some(field) = app.custom_theme.input_focused {
                    match vk {
                        x if x == VK_RETURN.0 => {
                            app.commit_custom_color_input();
                            return (true, None);
                        }
                        x if x == VK_ESCAPE.0 => {
                            app.cancel_custom_color_input();
                            return (true, None);
                        }
                        x if x == VK_BACK.0 => {
                            if app.custom_theme.input_replace_on_type {
                                app.custom_theme.input_buf.clear();
                                app.custom_theme.input_replace_on_type = false;
                            } else {
                                app.custom_theme.input_buf.pop();
                            }
                            app.request_repaint();
                            return (true, None);
                        }
                        x if ctrl && x == b'V' as u16 => {
                            if let Some(clip) = read_text_from_clipboard() {
                                if let Some(rgb) = parse_hex_rgb(&clip) {
                                    app.custom_theme.input_buf = format!("{:06X}", rgb);
                                    app.custom_theme.input_replace_on_type = false;
                                    match field {
                                        CustomColorField::Accent => {
                                            app.config.custom_theme.accent_rgb = rgb;
                                        }
                                        CustomColorField::Surface => {
                                            app.config.custom_theme.surface_rgb = rgb;
                                        }
                                    }
                                    app.apply_theme_live();
                                    app.commit_custom_color_input();
                                }
                            }
                            return (true, None);
                        }
                        _ => {}
                    }
                }
                if app.cover.input_focused {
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
                            if app.cover.input_replace_on_type {
                                app.cover.input_buf.clear();
                                app.cover.input_replace_on_type = false;
                            } else {
                                app.cover.input_buf.pop();
                            }
                            if !app.cover.input_buf.is_empty() {
                                let cur = app.active_cover_offset();
                                let val = parse_cover_coord_input(&app.cover.input_buf, cur);
                                if !app.config.video_path.is_empty() && val != cur {
                                    app.set_active_cover_offset(val);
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
                    if app.cover.dragging {
                        app.cancel_cover_input();
                        let _ = ReleaseCapture();
                    } else if let Some(sid) = app.sliders.active.take() {
                        app.sliders.drag_frac = None;
                        app.restore_slider_raw_value(sid, app.sliders.drag_start_val);
                        let _ = ReleaseCapture();
                        app.request_repaint();
                    } else if app.viewport.drag_wallpaper.take().is_some() {
                        let _ = ReleaseCapture();
                        app.request_repaint();
                    } else if app.viewport.dragging_scrollbar {
                        app.viewport.dragging_scrollbar = false;
                        let _ = ReleaseCapture();
                        app.request_repaint();
                    } else if app.overlays.active_info.take().is_some() {
                        app.request_repaint();
                    } else if lparam.0 & (1 << 30) == 0 {
                        let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                    true
                } else if app.viewport.dragging_scrollbar || app.cover.dragging
                    || app.sliders.active.is_some() || app.viewport.drag_wallpaper.is_some()
                {
                    true
                } else if ctrl {
                    let tabs = [Tab::Wallpapers, Tab::Playback, Tab::Power, Tab::System];
                    let index = match vk {
                        0x31..=0x34 => (vk - 0x31) as usize,
                        k if k == VK_TAB.0 => (app.tab as usize + if shift { 3 } else { 1 }) % tabs.len(),
                        _ => return (false, None),
                    };
                    app.commit_cover_input();
                    app.commit_custom_color_input();
                    deferred_task = app.execute_action(Action::SelectTab(tabs[index]));
                    true
                } else if !app.cover.input_focused && app.custom_theme.input_focused.is_none() {
                    let (top, bottom) = app.viewport.body_bounds;
                    let page = (bottom - top - H_ROW).max(H_ROW);
                    let view = &mut app.viewport;
                    view.scroll_y = match vk {
                        k if k == VK_HOME.0 => 0.0,
                        k if k == VK_END.0 => view.max_scroll,
                        k if k == VK_PRIOR.0 => (view.scroll_y - page).max(0.0),
                        k if k == VK_NEXT.0 => (view.scroll_y + page).min(view.max_scroll),
                        _ => return (false, None),
                    };
                    app.overlays.active_info = None;
                    app.last_hover_idx = None;
                    app.request_repaint();
                    true
                } else {
                    false
                }
            }
            WM_MOUSEWHEEL => {
                if app.overlays.star_prompt_open || app.viewport.drag_wallpaper.is_some()
                    || app.viewport.dragging_scrollbar || app.cover.dragging || app.sliders.active.is_some()
                {
                    return (true, None);
                }
                let raw_delta = ((wparam.0 >> 16) as u16) as i16;
                if let Some(menu) = &mut app.overlays.card_menu {
                    menu.scroll_y = (menu.scroll_y - f32::from(raw_delta) * 0.5).clamp(0.0, menu.max_scroll);
                    menu.selected = None;
                    app.request_repaint();
                    return (true, None);
                }
                let mut cursor = POINT {
                    x: (lparam.0 & 0xFFFF) as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                if ScreenToClient(hwnd, &mut cursor).as_bool() {
                    app.mouse_x = cursor.x as f32 * 96.0 / app.renderer.dpi;
                    app.mouse_y = cursor.y as f32 * 96.0 / app.renderer.dpi;
                }
                let (top, bottom) = app.viewport.body_bounds;
                if app.mouse_y < top || app.mouse_y >= bottom || raw_delta == 0 {
                    return (true, None);
                }
                let over_cover_ctrl = app
                    .cover.input_rect
                    .is_some_and(|rc| pt_in_rect(app.mouse_x, app.mouse_y, rc))
                    || app
                        .cover.preview
                        .is_some_and(|cp| pt_in_rect(app.mouse_x, app.mouse_y, cp.vid_rect));
                if over_cover_ctrl {
                    let shift = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
                    let step = if shift { 5 } else { 2 };
                    let delta = if raw_delta > 0 { step } else { -step };
                    app.nudge_cover_offset(delta);
                    return (true, None);
                }
                if let Some(sid) = app.slider_at(app.mouse_x, app.mouse_y) {
                    if let Some(sl) = app.slider_geom(sid) {
                        let shift = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
                        let step = match (shift, sid) {
                            (false, _) => 1,
                            (true, SliderId::TranscodeBitrate) => 5,
                            (true, _) => 10,
                        };
                        let delta = if raw_delta > 0 { step } else { -step };
                        let cur = app.slider_step(sid) as i32;
                        let next = (cur + delta).clamp(sl.min as i32, sl.max as i32) as u32;
                        if app.apply_slider_step(sid, next) {
                            let s = tr(app.lang);
                            app.save_and_reload(s.toast_saved);
                        }
                        return (true, None);
                    }
                }
                let delta = raw_delta as f32;
                app.viewport.scroll_y = (app.viewport.scroll_y - delta * 0.42).clamp(0.0, app.viewport.max_scroll);
                app.overlays.active_info = None;
                app.overlays.card_menu = None;
                app.request_repaint();
                true
            }
            WM_DROPFILES => {
                let hdrop = HDROP(wparam.0 as *mut _);
                if app.overlays.star_prompt_open {
                    DragFinish(hdrop);
                    return (true, None);
                }
                app.overlays.card_menu = None;
                app.overlays.active_info = None;
                app.commit_cover_input();
                app.commit_custom_color_input();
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
            WM_MEDIA_READY => {
                app.handle_media_ready();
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
                if wparam.0 == TIMER_TOAST {
                    let _ = KillTimer(hwnd, TIMER_TOAST);
                    app.overlays.toast = None;
                    app.request_repaint();
                } else if wparam.0 == TIMER_COVER_SAVE {
                    app.push_cover_offset_live(true);
                } else if wparam.0 == TIMER_LIBRARY_SCROLL {
                    if !app.viewport.drag_wallpaper.as_ref().is_some_and(|drag| drag.active) {
                        let _ = KillTimer(hwnd, TIMER_LIBRARY_SCROLL);
                    } else if scroll_dragged_library(&mut app.viewport, app.mouse_x, app.mouse_y) {
                        app.request_repaint();
                    }
                } else if wparam.0 == TIMER_WAVE_ANIM {
                    if app.jobs.optimizing
                        && IsWindowVisible(hwnd).as_bool()
                        && !IsIconic(hwnd).as_bool()
                    {
                        app.jobs.wave_phase = (app.jobs.wave_phase + 0.14) % (std::f32::consts::TAU * 64.0);
                        app.request_repaint();
                    } else if !app.jobs.optimizing {
                        let _ = KillTimer(hwnd, TIMER_WAVE_ANIM);
                    }
                } else if wparam.0 == TIMER_UI_ANIM {
                    let _ = app.tick_ui_animations();
                    if IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() {
                        app.request_repaint();
                    }
                } else if wparam.0 == TIMER_TELEMETRY_POLL
                    && IsWindowVisible(hwnd).as_bool()
                    && !IsIconic(hwnd).as_bool()
                {
                    app.request_async_telemetry();
                }
                true
            }
            WM_CLOSE => {
                app.commit_cover_input();
                app.commit_custom_color_input();
                app.push_cover_offset_live(true);
                if app.jobs.writing_files() {
                    // This window owns the worker threads. Exiting here would abandon their files.
                    app.jobs.close_after_work = true;
                    app.overlays.toast = None;
                    deferred_task = Some(DeferredUiTask::ShowWindowCmd { hwnd, cmd: SW_MINIMIZE });
                    true
                } else {
                    app.jobs.close_after_work && app.jobs.telemetry_rx.is_some()
                }
            }
            WM_DESTROY => {
                let _ = KillTimer(hwnd, TIMER_LIBRARY_SCROLL);
                let _ = KillTimer(hwnd, TIMER_COVER_SAVE);
                let _ = KillTimer(hwnd, TIMER_TOAST);
                let _ = KillTimer(hwnd, TIMER_WAVE_ANIM);
                let _ = KillTimer(hwnd, TIMER_UI_ANIM);
                app.anims.timer_active = false;
                PostQuitMessage(0);
                true
            }
            _ => false,
        };
        if app.jobs.close_after_work && matches!(
            msg, WM_OPTIMIZE_DONE | WM_DELETE_DONE | WM_INSTALL_DONE | WM_TELEMETRY_READY
        ) {
            if app.overlays.toast_error && app.overlays.toast.is_some() {
                app.jobs.close_after_work = false;
                deferred_task = Some(DeferredUiTask::ShowWindowCmd { hwnd, cmd: SW_RESTORE });
            } else if !app.jobs.writing_files() && app.jobs.telemetry_rx.is_none() {
                // Flush the final engine reload before the settings process exits.
                let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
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
