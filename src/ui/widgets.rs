#![allow(dead_code)] // Progressively wired across UI v2 phases P1..P4.

use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};

use crate::i18n::tr;

use super::metrics::{
    H_CTRL, H_ROW, R_CARD, R_CTRL, R_INNER, SECTION_LABEL_H, SP_1, SP_2, SP_3, SP_4,
};
use super::{estimate_text_width_dip, pt_in_rect, rect, Action, HitRegion, SettingsApp};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ButtonKind {
    Primary,
    Secondary,
    Subtle,
    Danger,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InfoBarKind {
    Info,
    Warn,
}

#[derive(Debug, Clone)]
pub(super) struct SegmentedRowLayout {
    pub two_tier: bool,
    pub row_h: f32,
    pub track_rect: D2D_RECT_F,
    pub seg_rects: Vec<D2D_RECT_F>,
}

pub(super) fn strip_legacy_icon_prefix(label: &str) -> &str {
    label.trim_start_matches(|c: char| {
        matches!(c, '+' | '⏸' | '▶' | '✎' | '✓') || c.is_whitespace()
    })
}

pub(super) fn compute_segmented_widths(labels: &[&str]) -> Vec<f32> {
    labels
        .iter()
        .map(|lbl| (estimate_text_width_dip(lbl) + 20.0).max(40.0))
        .collect()
}

pub(super) fn measure_segmented_width(labels: &[&str]) -> f32 {
    let widths = compute_segmented_widths(labels);
    let n = widths.len().max(1);
    4.0 + widths.iter().sum::<f32>() + (n.saturating_sub(1) as f32) * 2.0
}

pub(super) fn measure_segmented_row_height(
    w: f32,
    title: &str,
    has_info: bool,
    labels: &[&str],
) -> f32 {
    let seg_widths = compute_segmented_widths(labels);
    let title_w = estimate_text_width_dip(title);
    compute_segmented_row_layout(0.0, 0.0, w, title_w, has_info, &seg_widths).row_h
}

pub(super) fn compute_segmented_row_layout(
    x: f32,
    y: f32,
    w: f32,
    title_w: f32,
    has_info: bool,
    seg_widths: &[f32],
) -> SegmentedRowLayout {
    let n = seg_widths.len().max(1);
    let inner_pad = 2.0f32;
    let seg_gap = 2.0f32;
    let natural_track_w =
        inner_pad * 2.0 + seg_widths.iter().sum::<f32>() + (n.saturating_sub(1) as f32) * seg_gap;
    let info_extra = if has_info { 24.0 } else { 0.0 };
    let avail_w = w - title_w - info_extra - 48.0;

    if !seg_widths.is_empty() && natural_track_w <= avail_w {
        let track_right = x + w - SP_4;
        let track_left = track_right - natural_track_w;
        let cy = y + H_ROW * 0.5;
        let track_rect = rect(
            track_left,
            cy - H_CTRL * 0.5,
            track_right,
            cy + H_CTRL * 0.5,
        );
        let mut seg_rects = Vec::with_capacity(seg_widths.len());
        let mut sx = track_left + inner_pad;
        let seg_top = track_rect.top + inner_pad;
        let seg_bot = track_rect.bottom - inner_pad;
        for &sw in seg_widths {
            seg_rects.push(rect(sx, seg_top, sx + sw, seg_bot));
            sx += sw + seg_gap;
        }
        SegmentedRowLayout {
            two_tier: false,
            row_h: H_ROW,
            track_rect,
            seg_rects,
        }
    } else {
        let row_h = 76.0;
        let track_left = x + SP_4;
        let track_right = (x + w - SP_4).max(track_left + 40.0);
        let track_top = y + 36.0;
        let track_rect = rect(track_left, track_top, track_right, track_top + H_CTRL);
        let inner_w = (track_rect.right - track_rect.left - inner_pad * 2.0).max(20.0);
        let seg_w = (inner_w - (n.saturating_sub(1) as f32) * seg_gap) / n as f32;
        let mut seg_rects = Vec::with_capacity(seg_widths.len());
        let seg_top = track_rect.top + inner_pad;
        let seg_bot = track_rect.bottom - inner_pad;
        for i in 0..seg_widths.len() {
            let sx = track_left + inner_pad + i as f32 * (seg_w + seg_gap);
            seg_rects.push(rect(sx, seg_top, sx + seg_w, seg_bot));
        }
        SegmentedRowLayout {
            two_tier: true,
            row_h,
            track_rect,
            seg_rects,
        }
    }
}

impl SettingsApp {
    pub(super) fn draw_section_label_v2(&self, x: f32, y: f32, w: f32, title: &str) -> f32 {
        self.renderer.draw_text(
            title,
            rect(x, y, x + w, y + SECTION_LABEL_H),
            &self.renderer.font_heading,
            self.palette.text_primary,
            false,
            false,
            true,
        );
        y + SECTION_LABEL_H
    }

    pub(super) fn draw_card(&self, rc: D2D_RECT_F) {
        let p = self.palette;
        self.renderer.fill_glass(rc, R_CARD, p.card_bg, p.glass_rim);
        self.renderer
            .stroke_round_rect(rc, R_CARD, p.card_border, 1.0);
    }

    pub(super) fn draw_row_divider(&self, x: f32, y: f32, w: f32) {
        self.renderer
            .draw_line(x + SP_4, y, x + w - SP_4, y, self.palette.divider, 1.0);
    }

    fn draw_row_title_and_info(
        &mut self,
        x: f32,
        y: f32,
        max_right: f32,
        row_h: f32,
        title: &str,
        info: &str,
    ) {
        let p = self.palette;
        let has_info = !info.is_empty();
        let title_left = x + SP_4;
        let title_max = if has_info {
            (max_right - 24.0).max(title_left + 20.0)
        } else {
            max_right.max(title_left + 20.0)
        };
        self.renderer.draw_text(
            title,
            rect(title_left, y, title_max, y + row_h),
            &self.renderer.font_body,
            p.text_primary,
            false,
            false,
            true,
        );
        if has_info {
            let info_cx = (title_left + estimate_text_width_dip(title) + 12.0).min(max_right - 10.0);
            self.draw_info_button(info_cx, y + row_h * 0.5, info);
        }
    }

    fn draw_segmented_track<T: Copy + PartialEq>(
        &mut self,
        track_rect: D2D_RECT_F,
        seg_rects: &[D2D_RECT_F],
        options: &[(&str, T)],
        current: T,
        make_action: fn(T) -> Action,
    ) {
        let p = self.palette;
        self.renderer
            .fill_round_rect(track_rect, R_CTRL, p.control_bg);
        self.renderer
            .stroke_round_rect(track_rect, R_CTRL, p.control_border, 1.0);

        for (i, ((lbl, val), &brc)) in options.iter().zip(seg_rects.iter()).enumerate() {
            let _ = i;
            let active = *val == current;
            let hov = pt_in_rect(self.mouse_x, self.mouse_y, brc);
            if active {
                self.renderer.fill_round_rect(brc, R_INNER, p.accent);
                self.renderer.draw_text(
                    lbl,
                    brc,
                    &self.renderer.font_small,
                    p.accent_text,
                    true,
                    false,
                    true,
                );
            } else {
                if hov {
                    self.renderer.fill_round_rect(brc, R_INNER, p.nav_hover);
                }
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

    pub(super) fn draw_segmented<T: Copy + PartialEq>(
        &mut self,
        right_x: f32,
        cy: f32,
        options: &[(&str, T)],
        current: T,
        make_action: fn(T) -> Action,
    ) -> f32 {
        let labels: Vec<&str> = options.iter().map(|(l, _)| *l).collect();
        let seg_widths = compute_segmented_widths(&labels);
        let n = seg_widths.len().max(1);
        let inner_pad = 2.0f32;
        let seg_gap = 2.0f32;
        let total_w =
            inner_pad * 2.0 + seg_widths.iter().sum::<f32>() + (n.saturating_sub(1) as f32) * seg_gap;
        let track_rect = rect(
            right_x - total_w,
            cy - H_CTRL * 0.5,
            right_x,
            cy + H_CTRL * 0.5,
        );
        let mut seg_rects = Vec::with_capacity(seg_widths.len());
        let mut sx = track_rect.left + inner_pad;
        let seg_top = track_rect.top + inner_pad;
        let seg_bot = track_rect.bottom - inner_pad;
        for &sw in &seg_widths {
            seg_rects.push(rect(sx, seg_top, sx + sw, seg_bot));
            sx += sw + seg_gap;
        }
        self.draw_segmented_track(track_rect, &seg_rects, options, current, make_action);
        total_w
    }

    pub(super) fn draw_segmented_equal<T: Copy + PartialEq>(
        &mut self,
        track_rect: D2D_RECT_F,
        options: &[(&str, T)],
        current: T,
        make_action: fn(T) -> Action,
    ) {
        let n = options.len().max(1);
        let inner_pad = 2.0f32;
        let seg_gap = 2.0f32;
        let inner_w = (track_rect.right - track_rect.left - inner_pad * 2.0).max(20.0);
        let seg_w = (inner_w - (n.saturating_sub(1) as f32) * seg_gap) / n as f32;
        let seg_top = track_rect.top + inner_pad;
        let seg_bot = track_rect.bottom - inner_pad;
        let mut seg_rects = Vec::with_capacity(options.len());
        for i in 0..options.len() {
            let sx = track_rect.left + inner_pad + i as f32 * (seg_w + seg_gap);
            seg_rects.push(rect(sx, seg_top, sx + seg_w, seg_bot));
        }
        self.draw_segmented_track(track_rect, &seg_rects, options, current, make_action);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_segmented_row<T: Copy + PartialEq>(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        title: &str,
        info: &str,
        options: &[(&str, T)],
        current: T,
        draw_divider: bool,
        make_action: fn(T) -> Action,
    ) -> f32 {
        let labels: Vec<&str> = options.iter().map(|(l, _)| *l).collect();
        let seg_widths = compute_segmented_widths(&labels);
        let title_w = estimate_text_width_dip(title);
        let layout =
            compute_segmented_row_layout(x, y, w, title_w, !info.is_empty(), &seg_widths);

        if layout.two_tier {
            self.draw_row_title_and_info(
                x,
                y + SP_2,
                x + w - SP_4,
                22.0,
                title,
                info,
            );
        } else {
            self.draw_row_title_and_info(
                x,
                y,
                layout.track_rect.left - SP_3,
                H_ROW,
                title,
                info,
            );
        }
        self.draw_segmented_track(
            layout.track_rect,
            &layout.seg_rects,
            options,
            current,
            make_action,
        );
        if draw_divider {
            self.draw_row_divider(x, y + layout.row_h, w);
        }
        y + layout.row_h
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_toggle_row(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        title: &str,
        info: &str,
        on: bool,
        draw_divider: bool,
        action: Action,
    ) -> f32 {
        let p = self.palette;
        let s = tr(self.lang);
        let row_hit = rect(x + SP_1, y + SP_1, x + w - SP_1, y + H_ROW - SP_1);
        if pt_in_rect(self.mouse_x, self.mouse_y, row_hit) {
            self.renderer.fill_round_rect(row_hit, R_CTRL, p.nav_hover);
        }

        let state_lbl = if on { s.state_on } else { s.state_off };
        let state_w = estimate_text_width_dip(state_lbl).max(22.0);
        let pill_w = 40.0f32;
        let pill_h = 20.0f32;
        let pill_right = x + w - SP_4;
        let pill_left = pill_right - pill_w;
        let pill_top = y + (H_ROW - pill_h) * 0.5;
        let sw = rect(pill_left, pill_top, pill_right, pill_top + pill_h);

        let state_right = pill_left - SP_2;
        let state_left = state_right - state_w - 8.0;
        self.renderer.draw_text(
            state_lbl,
            rect(state_left, y, state_right, y + H_ROW),
            &self.renderer.font_small,
            p.text_secondary,
            false,
            true,
            true,
        );

        if on {
            self.renderer.fill_round_rect(sw, 10.0, p.accent);
            self.renderer
                .fill_circle(sw.right - 10.0, pill_top + 10.0, 6.0, p.accent_text);
        } else {
            self.renderer.fill_round_rect(sw, 10.0, p.control_bg);
            self.renderer
                .stroke_round_rect(sw, 10.0, p.control_border, 1.1);
            self.renderer
                .fill_circle(sw.left + 10.0, pill_top + 10.0, 5.6, p.text_secondary);
        }

        // Push row hit BEFORE info button so clicking the `i` badge wins over toggling.
        self.hits.push(HitRegion {
            rect: row_hit,
            action,
        });
        self.draw_row_title_and_info(x, y, state_left - SP_2, H_ROW, title, info);

        if draw_divider {
            self.draw_row_divider(x, y + H_ROW, w);
        }
        y + H_ROW
    }

    pub(super) fn draw_button_v2(
        &mut self,
        brc: D2D_RECT_F,
        icon: Option<&str>,
        label: &str,
        kind: ButtonKind,
        action: Action,
    ) {
        let p = self.palette;
        let hov = pt_in_rect(self.mouse_x, self.mouse_y, brc);
        let text_col = match kind {
            ButtonKind::Primary => {
                if hov {
                    self.renderer.fill_round_rect_gradient(
                        brc,
                        R_CTRL,
                        p.accent_hover_start,
                        p.accent_hover_mid,
                        p.accent_hover_end,
                    );
                } else {
                    self.renderer.fill_round_rect_gradient(
                        brc,
                        R_CTRL,
                        p.accent_start,
                        p.accent_mid,
                        p.accent_end,
                    );
                }
                p.accent_text
            }
            ButtonKind::Secondary => {
                self.renderer.fill_round_rect(
                    brc,
                    R_CTRL,
                    if hov { p.card_hover } else { p.control_bg },
                );
                self.renderer
                    .stroke_round_rect(brc, R_CTRL, p.control_border, 1.0);
                p.text_primary
            }
            ButtonKind::Subtle => {
                if hov {
                    self.renderer.fill_round_rect(brc, R_CTRL, p.nav_hover);
                }
                p.text_primary
            }
            ButtonKind::Danger => {
                if hov {
                    self.renderer.fill_round_rect(
                        brc,
                        R_CTRL,
                        D2D1_COLOR_F {
                            a: 0.14,
                            ..p.danger
                        },
                    );
                }
                p.danger
            }
        };

        let font = if kind == ButtonKind::Primary {
            &self.renderer.font_body_semi
        } else {
            &self.renderer.font_body
        };

        if let Some(glyph) = icon {
            let clean_label = strip_legacy_icon_prefix(label);
            let icon_w = 16.0;
            let gap = 6.0;
            let label_w = estimate_text_width_dip(clean_label);
            let total_w = icon_w + gap + label_w;
            let bw = brc.right - brc.left;
            let start_x = brc.left + ((bw - total_w) * 0.5).max(8.0);
            self.renderer.draw_text(
                glyph,
                rect(start_x, brc.top, start_x + icon_w, brc.bottom),
                &self.renderer.font_icon_sm,
                text_col,
                true,
                false,
                true,
            );
            self.renderer.draw_text(
                clean_label,
                rect(start_x + icon_w + gap, brc.top, brc.right - 6.0, brc.bottom),
                font,
                text_col,
                false,
                false,
                true,
            );
        } else {
            self.renderer
                .draw_text(label, brc, font, text_col, true, false, true);
        }
        self.hits.push(HitRegion { rect: brc, action });
    }

    pub(super) fn draw_icon_button(
        &mut self,
        brc: D2D_RECT_F,
        glyph: &str,
        danger: bool,
        action: Action,
    ) {
        let p = self.palette;
        let hov = pt_in_rect(self.mouse_x, self.mouse_y, brc);
        if hov {
            let bg = if danger {
                D2D1_COLOR_F {
                    a: 0.14,
                    ..p.danger
                }
            } else {
                p.nav_hover
            };
            self.renderer.fill_round_rect(brc, R_CTRL, bg);
        }
        let col = if danger && hov {
            p.danger
        } else if hov {
            p.text_primary
        } else {
            p.text_secondary
        };
        self.renderer
            .draw_text(glyph, brc, &self.renderer.font_icon, col, true, false, true);
        self.hits.push(HitRegion { rect: brc, action });
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_info_bar(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        kind: InfoBarKind,
        text: &str,
        primary: Option<(&str, Action)>,
        dismiss_action: Option<Action>,
    ) -> f32 {
        let p = self.palette;
        let (bar_col, bg_alpha) = match kind {
            InfoBarKind::Info => (p.accent, 0.10),
            InfoBarKind::Warn => (p.status_eco, 0.14),
        };
        let btn_w = primary
            .as_ref()
            .map(|(lbl, _)| (estimate_text_width_dip(lbl) + 24.0).clamp(76.0, 140.0))
            .unwrap_or(0.0);
        let dismiss_w = if dismiss_action.is_some() { 28.0 } else { 0.0 };
        let right_reserved = SP_3
            + if btn_w > 0.0 { btn_w + SP_2 } else { 0.0 }
            + if dismiss_w > 0.0 { dismiss_w + SP_1 } else { 0.0 };
        let text_avail_w = (w - SP_4 - right_reserved).max(80.0);
        let bar_h = if estimate_text_width_dip(text) > text_avail_w {
            56.0
        } else {
            40.0
        };
        let rc = rect(x, y, x + w, y + bar_h);
        self.renderer
            .fill_round_rect(rc, R_CARD, D2D1_COLOR_F { a: bg_alpha, ..bar_col });
        self.renderer.stroke_round_rect(
            rc,
            R_CARD,
            D2D1_COLOR_F { a: 0.28, ..bar_col },
            1.0,
        );
        self.renderer.fill_round_rect(
            rect(x + 4.0, y + 6.0, x + 7.0, y + bar_h - 6.0),
            1.5,
            bar_col,
        );

        let text_rc = rect(
            x + SP_4,
            y + 4.0,
            x + w - right_reserved,
            y + bar_h - 4.0,
        );
        self.renderer.draw_text(
            text,
            text_rc,
            &self.renderer.font_tooltip,
            p.text_primary,
            false,
            false,
            true,
        );

        let mut rx = x + w - SP_3;
        if let Some(d_act) = dismiss_action {
            let drc = rect(rx - 26.0, y + (bar_h - 26.0) * 0.5, rx, y + (bar_h + 26.0) * 0.5);
            self.draw_icon_button(drc, "\u{E711}", false, d_act);
            rx -= 28.0 + SP_1;
        }
        if let Some((lbl, act)) = primary {
            let brc = rect(rx - btn_w, y + (bar_h - H_CTRL) * 0.5, rx, y + (bar_h + H_CTRL) * 0.5);
            self.draw_button_v2(brc, None, lbl, ButtonKind::Secondary, act);
        }
        y + bar_h
    }

    pub(super) fn draw_chip(
        &mut self,
        rc: D2D_RECT_F,
        label: &str,
        selected: bool,
        is_create: bool,
        action: Action,
    ) {
        let p = self.palette;
        let hov = pt_in_rect(self.mouse_x, self.mouse_y, rc);
        let radius = 14.0;
        if selected {
            self.renderer.fill_round_rect(rc, radius, p.accent);
            self.renderer.draw_text(
                label,
                rc,
                &self.renderer.font_small,
                p.accent_text,
                true,
                false,
                true,
            );
        } else if is_create {
            let clean_label = strip_legacy_icon_prefix(label);
            if hov {
                self.renderer.fill_round_rect(rc, radius, p.mint_soft);
            }
            self.renderer
                .stroke_round_rect(rc, radius, p.mint_border, 1.0);
            let icon_rc = rect(rc.left + 8.0, rc.top, rc.left + 22.0, rc.bottom);
            self.renderer.draw_text(
                "\u{E710}",
                icon_rc,
                &self.renderer.font_icon_sm,
                p.mint_text,
                true,
                false,
                true,
            );
            self.renderer.draw_text(
                clean_label,
                rect(rc.left + 22.0, rc.top, rc.right - 8.0, rc.bottom),
                &self.renderer.font_small,
                p.mint_text,
                false,
                false,
                true,
            );
        } else {
            self.renderer.fill_round_rect(
                rc,
                radius,
                if hov { p.card_hover } else { p.control_bg },
            );
            self.renderer
                .stroke_round_rect(rc, radius, p.control_border, 1.0);
            self.renderer.draw_text(
                label,
                rc,
                &self.renderer.font_small,
                p.text_primary,
                true,
                false,
                true,
            );
        }
        self.hits.push(HitRegion { rect: rc, action });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segmented_row_switches_to_two_tier_on_overflow() {
        // Fits on single row when wide enough
        let segs = compute_segmented_widths(&["24", "30", "60", "Native"]);
        let fits = compute_segmented_row_layout(20.0, 100.0, 600.0, 90.0, true, &segs);
        assert!(!fits.two_tier);
        assert_eq!(fits.row_h, H_ROW);
        assert!(fits.track_rect.right <= 620.0 - 16.0 + 0.01);

        // Overflows on narrow width or long localized labels -> two-tier 76px layout
        let long_segs = compute_segmented_widths(&[
            "Off",
            "On video end",
            "5m",
            "15m",
            "30m",
            "60m",
            "On boot",
        ]);
        let tight = compute_segmented_row_layout(20.0, 100.0, 480.0, 140.0, true, &long_segs);
        assert!(tight.two_tier);
        assert_eq!(tight.row_h, 76.0);
        assert!((tight.track_rect.left - 36.0).abs() < 0.01);
        assert!((tight.track_rect.right - 484.0).abs() < 0.01);
        assert_eq!(tight.seg_rects.len(), 7);
    }

    #[test]
    fn strip_legacy_icon_prefix_removes_old_unicode_glyphs() {
        assert_eq!(strip_legacy_icon_prefix("⏸ 暂停"), "暂停");
        assert_eq!(strip_legacy_icon_prefix("▶ Resume"), "Resume");
        assert_eq!(strip_legacy_icon_prefix("+ 新建分组"), "新建分组");
        assert_eq!(strip_legacy_icon_prefix("✎ Edit Order"), "Edit Order");
        assert_eq!(strip_legacy_icon_prefix("✓ Done"), "Done");
        assert_eq!(strip_legacy_icon_prefix("Install"), "Install");
    }
}
