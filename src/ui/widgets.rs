use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};

use crate::i18n::tr;

use super::metrics::{
    H_CTRL, H_ROW, H_ROW_SUB, R_CARD, R_CTRL, R_INNER, SECTION_LABEL_H, SP_1, SP_2, SP_3, SP_4,
};
use super::{
    estimate_text_width_dip, pt_in_rect, rect, rgba, Action, HitRegion, SettingsApp, SliderGeom,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ButtonKind {
    Primary,
    Secondary,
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

#[derive(Debug, Clone, Copy)]
pub(super) struct SliderRowLayout {
    pub two_tier: bool,
    pub row_h: f32,
    pub track_left: f32,
    pub track_right: f32,
    pub track_cy: f32,
    pub hit_rect: D2D_RECT_F,
    pub value_rect: D2D_RECT_F,
}

pub(super) fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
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

fn segmented_label_width(title: &str, has_icon: bool, has_sub: bool) -> f32 {
    // Leave room for the whole summary even when the row title is very short.
    let text = estimate_text_width_dip(title).max(if has_sub { 220.0 } else { 0.0 });
    text + if has_icon { 28.0 } else { 0.0 }
}

pub(super) fn measure_settings_segmented_row_height(
    w: f32,
    title: &str,
    has_icon: bool,
    has_sub: bool,
    has_info: bool,
    labels: &[&str],
) -> f32 {
    let seg_widths = compute_segmented_widths(labels);
    let title_w = segmented_label_width(title, has_icon, has_sub);
    let mut layout = compute_segmented_row_layout(0.0, 0.0, w, title_w, has_info, &seg_widths);
    if has_sub {
        layout.row_h = if layout.two_tier { 88.0 } else { H_ROW_SUB };
    }
    layout.row_h
}

pub(super) fn measure_settings_slider_row_height(
    w: f32,
    title: &str,
    has_icon: bool,
    has_sub: bool,
    has_info: bool,
    value_w: f32,
) -> f32 {
    let title_w = estimate_text_width_dip(title) + if has_icon { 28.0 } else { 0.0 };
    let mut layout = compute_slider_row_layout(0.0, 0.0, w, title_w, has_info, value_w);
    if has_sub {
        layout.row_h = if layout.two_tier { 88.0 } else { H_ROW_SUB };
    }
    layout.row_h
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

pub(super) fn compute_slider_row_layout(
    x: f32,
    y: f32,
    w: f32,
    title_w: f32,
    has_info: bool,
    value_w: f32,
) -> SliderRowLayout {
    const TRACK_MIN_W: f32 = 160.0;
    const TRACK_PREF_W: f32 = 220.0;
    const THUMB_PAD: f32 = 9.0;
    const VAL_GAP: f32 = 14.0;

    let label_w = value_w.max(46.0);
    let info_extra = if has_info { 24.0 } else { 0.0 };
    let avail_w = w - title_w - info_extra - 48.0;
    let min_group_w = label_w + VAL_GAP + TRACK_MIN_W + THUMB_PAD * 2.0;

    if avail_w >= min_group_w {
        let max_track = (avail_w - label_w - VAL_GAP - THUMB_PAD * 2.0).min(TRACK_PREF_W);
        let track_w = max_track.max(TRACK_MIN_W);
        let cy = y + H_ROW * 0.5;
        let track_right = x + w - SP_4 - THUMB_PAD;
        let track_left = track_right - track_w;
        let val_right = track_left - THUMB_PAD - VAL_GAP;
        let val_left = val_right - label_w;
        let hit_rect = rect(
            track_left - THUMB_PAD - 2.0,
            cy - 18.0,
            track_right + THUMB_PAD + 2.0,
            cy + 18.0,
        );
        SliderRowLayout {
            two_tier: false,
            row_h: H_ROW,
            track_left,
            track_right,
            track_cy: cy,
            hit_rect,
            value_rect: rect(val_left, y, val_right, y + H_ROW),
        }
    } else {
        let row_h = 76.0;
        let cy = y + 52.0;
        let val_right = x + w - SP_4;
        let val_left = (val_right - label_w).max(x + SP_4 + 80.0);
        let track_left = x + SP_4 + THUMB_PAD;
        let track_right = (x + w - SP_4 - THUMB_PAD).max(track_left + 40.0);
        let hit_rect = rect(
            track_left - THUMB_PAD - 2.0,
            cy - 18.0,
            track_right + THUMB_PAD + 2.0,
            cy + 18.0,
        );
        SliderRowLayout {
            two_tier: true,
            row_h,
            track_left,
            track_right,
            track_cy: cy,
            hit_rect,
            value_rect: rect(val_left, y + SP_2, val_right, y + SP_2 + 22.0),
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
        if p.ambient_waves {
            self.renderer.fill_glass(rc, R_CARD, p.card_bg, p.glass_rim);
            self.renderer
                .stroke_round_rect(rc, R_CARD, p.card_border, 1.0);
        } else {
            self.renderer.fill_round_rect(rc, R_CARD, p.card_bg);
            self.renderer
                .stroke_round_rect(rc, R_CARD, p.card_border, 1.0);
        }
    }

    pub(super) fn draw_row_divider(&self, x: f32, y: f32, w: f32) {
        self.renderer
            .draw_line(x + SP_4, y, x + w - SP_4, y, self.palette.divider, 1.0);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_row_title_and_sub(
        &mut self,
        x: f32,
        y: f32,
        max_right: f32,
        row_h: f32,
        icon: Option<&str>,
        title: &str,
        subtitle: &str,
        info: &str,
    ) {
        let p = self.palette;
        let has_info = !info.is_empty();
        let text_left = if let Some(glyph) = icon {
            let icon_rc = rect(x + SP_4, y, x + SP_4 + 18.0, y + row_h);
            self.renderer.draw_text(
                glyph,
                icon_rc,
                &self.renderer.font_icon,
                p.text_secondary,
                true,
                false,
                true,
            );
            x + SP_4 + 28.0
        } else {
            x + SP_4
        };
        let title_max = if has_info {
            (max_right - 24.0).max(text_left + 20.0)
        } else {
            max_right.max(text_left + 20.0)
        };
        if subtitle.is_empty() {
            self.renderer.draw_text(
                title,
                rect(text_left, y, title_max, y + row_h),
                &self.renderer.font_body,
                p.text_primary,
                false,
                false,
                true,
            );
        } else {
            self.renderer.draw_text(
                title,
                rect(text_left, y + 8.0, title_max, y + 30.0),
                &self.renderer.font_body,
                p.text_primary,
                false,
                false,
                true,
            );
            self.renderer.draw_text(
                subtitle,
                rect(text_left, y + 30.0, max_right.max(text_left + 20.0), y + 50.0),
                &self.renderer.font_small,
                p.text_secondary,
                false,
                false,
                true,
            );
        }
        if has_info {
            let info_y = if subtitle.is_empty() {
                y + row_h * 0.5
            } else {
                y + 19.0
            };
            let info_cx =
                (text_left + estimate_text_width_dip(title) + 18.0).min(max_right - 10.0);
            self.draw_info_button(info_cx, info_y, info);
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
            .fill_round_rect(track_rect, R_CTRL, p.seg_track_bg);
        self.renderer
            .stroke_round_rect(track_rect, R_CTRL, p.control_border, 1.0);

        for ((lbl, val), &brc) in options.iter().zip(seg_rects.iter()) {
            let active = *val == current;
            let hov = pt_in_rect(self.mouse_x, self.mouse_y, brc);
            let pressed = self.mouse_down && hov;
            if active {
                let pill_r = (R_INNER - 1.0).max(2.5);
                self.renderer.fill_round_rect(brc, pill_r, p.seg_pill_bg);
                self.renderer.stroke_elevation_round_rect(
                    brc,
                    pill_r,
                    p.seg_pill_border_top,
                    p.seg_pill_border_bottom,
                    1.0,
                );
                let bar_w = ((brc.right - brc.left) * 0.44).clamp(12.0, 22.0);
                let bar_x = (brc.left + brc.right - bar_w) * 0.5;
                self.renderer.fill_round_rect(
                    rect(bar_x, brc.bottom - 3.0, bar_x + bar_w, brc.bottom - 1.0),
                    1.0,
                    p.accent,
                );
                let txt_rc = rect(brc.left, brc.top - 1.0, brc.right, brc.bottom - 2.0);
                self.renderer.draw_text(
                    lbl,
                    txt_rc,
                    &self.renderer.font_caption,
                    p.text_primary,
                    true,
                    false,
                    true,
                );
            } else {
                if pressed {
                    self.renderer
                        .fill_round_rect(brc, (R_INNER - 1.0).max(2.5), p.nav_pressed);
                } else if hov {
                    self.renderer
                        .fill_round_rect(brc, (R_INNER - 1.0).max(2.5), p.nav_hover);
                }
                self.renderer.draw_text(
                    lbl,
                    brc,
                    &self.renderer.font_small,
                    if hov { p.text_primary } else { p.text_secondary },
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
    pub(super) fn draw_settings_segmented_row<T: Copy + PartialEq>(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        icon: Option<&str>,
        title: &str,
        subtitle: &str,
        info: &str,
        options: &[(&str, T)],
        current: T,
        draw_divider: bool,
        make_action: fn(T) -> Action,
    ) -> f32 {
        let labels: Vec<&str> = options.iter().map(|(l, _)| *l).collect();
        let seg_widths = compute_segmented_widths(&labels);
        let title_w = segmented_label_width(title, icon.is_some(), !subtitle.is_empty());
        let mut layout =
            compute_segmented_row_layout(x, y, w, title_w, !info.is_empty(), &seg_widths);
        if !subtitle.is_empty() {
            if layout.two_tier {
                layout.row_h = 88.0;
                let track_top = y + 50.0;
                let inner_pad = 2.0f32;
                let seg_top = track_top + inner_pad;
                let seg_bot = track_top + H_CTRL - inner_pad;
                layout.track_rect.top = track_top;
                layout.track_rect.bottom = track_top + H_CTRL;
                for sr in &mut layout.seg_rects {
                    sr.top = seg_top;
                    sr.bottom = seg_bot;
                }
            } else {
                layout.row_h = H_ROW_SUB;
                let cy = y + H_ROW_SUB * 0.5;
                let inner_pad = 2.0f32;
                layout.track_rect.top = cy - H_CTRL * 0.5;
                layout.track_rect.bottom = cy + H_CTRL * 0.5;
                for sr in &mut layout.seg_rects {
                    sr.top = layout.track_rect.top + inner_pad;
                    sr.bottom = layout.track_rect.bottom - inner_pad;
                }
            }
        }

        if layout.two_tier {
            let text_h = if subtitle.is_empty() { 22.0 } else { 50.0 };
            self.draw_row_title_and_sub(
                x,
                if subtitle.is_empty() { y + SP_2 } else { y },
                x + w - SP_4,
                text_h,
                icon,
                title,
                subtitle,
                info,
            );
        } else {
            self.draw_row_title_and_sub(
                x,
                y,
                layout.track_rect.left - SP_3,
                layout.row_h,
                icon,
                title,
                subtitle,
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
    pub(super) fn draw_settings_toggle_row(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        icon: Option<&str>,
        title: &str,
        subtitle: &str,
        info: &str,
        on: bool,
        anim_t: Option<f32>,
        draw_divider: bool,
        action: Action,
    ) -> f32 {
        let p = self.palette;
        let s = tr(self.lang);
        let row_h = if subtitle.is_empty() { H_ROW } else { H_ROW_SUB };
        let row_hit = rect(x + SP_1, y + SP_1, x + w - SP_1, y + row_h - SP_1);
        let hov = pt_in_rect(self.mouse_x, self.mouse_y, row_hit);
        let pressed = self.mouse_down && hov;
        if pressed {
            self.renderer.fill_round_rect(row_hit, R_CTRL, p.nav_pressed);
        } else if hov {
            self.renderer.fill_round_rect(row_hit, R_CTRL, p.nav_hover);
        }

        let state_lbl = if on { s.state_on } else { s.state_off };
        let state_w = estimate_text_width_dip(state_lbl).max(22.0);
        let pill_w = 40.0f32;
        let pill_h = 20.0f32;
        let pill_right = x + w - SP_4;
        let pill_left = pill_right - pill_w;
        let pill_top = y + (row_h - pill_h) * 0.5;
        let sw = rect(pill_left, pill_top, pill_right, pill_top + pill_h);

        let state_right = pill_left - SP_2;
        let state_left = state_right - state_w - 8.0;
        self.renderer.draw_text(
            state_lbl,
            rect(state_left, y, state_right, y + row_h),
            &self.renderer.font_small,
            p.text_secondary,
            false,
            true,
            true,
        );

        let t = anim_t
            .unwrap_or(if on { 1.0 } else { 0.0 })
            .clamp(0.0, 1.0);
        // Off track & border fade out smoothly as `t -> 1.0`.
        if t < 0.99 {
            let off_bg = if pressed {
                p.control_pressed
            } else if hov {
                p.nav_hover
            } else {
                rgba(0, 0, 0, 0.0)
            };
            if off_bg.a > 0.0 {
                self.renderer.fill_round_rect(
                    sw,
                    10.0,
                    D2D1_COLOR_F {
                        a: off_bg.a * (1.0 - t),
                        ..off_bg
                    },
                );
            }
            self.renderer.stroke_round_rect(
                sw,
                10.0,
                D2D1_COLOR_F {
                    a: p.control_strong_border.a * (1.0 - t),
                    ..p.control_strong_border
                },
                1.0,
            );
        }
        // On track fades in smoothly as `t -> 1.0`.
        if t > 0.01 {
            let on_base = if pressed {
                D2D1_COLOR_F {
                    a: 0.86,
                    ..p.accent
                }
            } else if hov {
                p.accent_hover_mid
            } else {
                p.accent
            };
            self.renderer.fill_round_rect(
                sw,
                10.0,
                D2D1_COLOR_F {
                    a: on_base.a * t,
                    ..on_base
                },
            );
        }

        let knob_cx = (sw.left + 10.0) + t * ((sw.right - 10.0) - (sw.left + 10.0));
        let off_col = if hov { p.text_primary } else { p.text_secondary };
        let knob_col = D2D1_COLOR_F {
            r: off_col.r + (p.accent_text.r - off_col.r) * t,
            g: off_col.g + (p.accent_text.g - off_col.g) * t,
            b: off_col.b + (p.accent_text.b - off_col.b) * t,
            a: off_col.a + (p.accent_text.a - off_col.a) * t,
        };
        if pressed {
            let half_w = 8.5f32;
            let kl = (knob_cx - half_w).clamp(sw.left + 2.5, sw.right - 19.5);
            self.renderer.fill_round_rect(
                rect(kl, pill_top + 3.0, kl + 17.0, pill_top + 17.0),
                7.0,
                knob_col,
            );
        } else {
            let rest_r = 5.8 + 0.2 * t;
            let kr = if hov { 7.0 } else { rest_r };
            self.renderer
                .fill_circle(knob_cx, pill_top + 10.0, kr, knob_col);
        }

        // Push row hit BEFORE info button so clicking the `i` badge wins over toggling.
        self.hits.push(HitRegion {
            rect: row_hit,
            action,
        });
        self.draw_row_title_and_sub(
            x,
            y,
            state_left - SP_2,
            row_h,
            icon,
            title,
            subtitle,
            info,
        );

        if draw_divider {
            self.draw_row_divider(x, y + row_h, w);
        }
        y + row_h
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_settings_slider_row(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        icon: Option<&str>,
        title: &str,
        subtitle: &str,
        info: &str,
        min: u32,
        max: u32,
        visual_frac: f32,
        is_off: bool,
        value_label: &str,
        value_w: f32,
        hovered: bool,
        dragging: bool,
        draw_divider: bool,
    ) -> (f32, SliderGeom) {
        let p = self.palette;
        let title_w =
            estimate_text_width_dip(title) + if icon.is_some() { 28.0 } else { 0.0 };
        let mut layout =
            compute_slider_row_layout(x, y, w, title_w, !info.is_empty(), value_w);
        if !subtitle.is_empty() {
            if layout.two_tier {
                layout.row_h = 88.0;
                layout.track_cy = y + 64.0;
                layout.hit_rect.top = layout.track_cy - 18.0;
                layout.hit_rect.bottom = layout.track_cy + 18.0;
            } else {
                layout.row_h = H_ROW_SUB;
                layout.track_cy = y + H_ROW_SUB * 0.5;
                layout.hit_rect.top = layout.track_cy - 18.0;
                layout.hit_rect.bottom = layout.track_cy + 18.0;
                layout.value_rect.top = y;
                layout.value_rect.bottom = y + H_ROW_SUB;
            }
        }

        if layout.two_tier {
            let text_h = if subtitle.is_empty() { 22.0 } else { 50.0 };
            self.draw_row_title_and_sub(
                x,
                if subtitle.is_empty() { y + SP_2 } else { y },
                layout.value_rect.left - SP_3,
                text_h,
                icon,
                title,
                subtitle,
                info,
            );
        } else {
            self.draw_row_title_and_sub(
                x,
                y,
                layout.value_rect.left - SP_3,
                layout.row_h,
                icon,
                title,
                subtitle,
                info,
            );
        }

        let frac = visual_frac.clamp(0.0, 1.0);
        let active = !is_off;
        let thumb_x = layout.track_left + frac * (layout.track_right - layout.track_left);
        let track_h = 4.0f32;
        let track_rc = rect(
            layout.track_left,
            layout.track_cy - track_h * 0.5,
            layout.track_right,
            layout.track_cy + track_h * 0.5,
        );

        let val_color = if dragging {
            p.accent
        } else if active {
            p.text_primary
        } else {
            p.text_secondary
        };
        let val_font = if active || dragging {
            &self.renderer.font_body_semi
        } else {
            &self.renderer.font_small
        };
        self.renderer.draw_text_tabular(
            value_label,
            layout.value_rect,
            val_font,
            val_color,
            false,
            true,
            true,
        );

        let rail_color = D2D1_COLOR_F {
            a: if p.dark { 0.24 } else { 0.22 },
            ..p.control_strong_border
        };
        self.renderer.fill_round_rect(track_rc, 2.0, rail_color);

        if thumb_x > layout.track_left + 1.0 {
            let fill_rc = rect(
                layout.track_left,
                track_rc.top,
                thumb_x,
                track_rc.bottom,
            );
            self.renderer.fill_round_rect(fill_rc, 2.0, p.accent);
        }

        if dragging {
            self.renderer.fill_circle(
                thumb_x,
                layout.track_cy,
                12.0,
                D2D1_COLOR_F {
                    a: if p.dark { 0.20 } else { 0.14 },
                    ..p.accent
                },
            );
        }

        let outer_r = if dragging || hovered { 8.5 } else { 8.0 };
        self.renderer.fill_circle(
            thumb_x,
            layout.track_cy + 1.0,
            outer_r + 0.4,
            D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: if p.dark { 0.28 } else { 0.12 },
            },
        );

        let thumb_outer_fill = if p.dark {
            D2D1_COLOR_F {
                r: 0.27,
                g: 0.28,
                b: 0.30,
                a: 1.0,
            }
        } else {
            D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 0.99,
            }
        };
        self.renderer
            .fill_circle(thumb_x, layout.track_cy, outer_r, thumb_outer_fill);
        let thumb_border = if dragging {
            p.accent
        } else {
            D2D1_COLOR_F {
                a: if p.dark { 0.18 } else { 0.16 },
                ..p.control_strong_border
            }
        };
        self.renderer
            .stroke_circle(thumb_x, layout.track_cy, outer_r, thumb_border, 1.0);

        let inner_r = if dragging {
            3.6
        } else if hovered {
            5.3
        } else {
            4.4
        };
        self.renderer.fill_circle(
            thumb_x,
            layout.track_cy,
            inner_r,
            if active || dragging {
                p.accent
            } else {
                p.text_secondary
            },
        );

        if draw_divider {
            self.draw_row_divider(x, y + layout.row_h, w);
        }

        let geom = SliderGeom {
            hit_rect: layout.hit_rect,
            track_left: layout.track_left,
            track_right: layout.track_right,
            min,
            max,
        };
        (y + layout.row_h, geom)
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
        let pressed = self.mouse_down && hov;
        let text_col = match kind {
            ButtonKind::Primary => {
                if !p.ambient_waves {
                    let fill = if pressed {
                        D2D1_COLOR_F {
                            a: 0.86,
                            ..p.accent
                        }
                    } else if hov {
                        p.accent_hover_mid
                    } else {
                        p.accent
                    };
                    self.renderer.fill_round_rect(brc, R_CTRL, fill);
                    if !pressed {
                        self.renderer.stroke_elevation_round_rect(
                            brc,
                            R_CTRL,
                            rgba(255, 255, 255, if p.dark { 0.24 } else { 0.16 }),
                            rgba(0, 0, 0, if p.dark { 0.20 } else { 0.24 }),
                            1.0,
                        );
                    }
                } else if hov {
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
                if pressed {
                    D2D1_COLOR_F {
                        a: 0.82,
                        ..p.accent_text
                    }
                } else {
                    p.accent_text
                }
            }
            ButtonKind::Secondary => {
                let fill = if pressed {
                    p.control_pressed
                } else if hov {
                    p.control_hover
                } else {
                    p.control_bg
                };
                self.renderer.fill_round_rect(brc, R_CTRL, fill);
                if pressed {
                    self.renderer
                        .stroke_round_rect(brc, R_CTRL, p.control_border, 1.0);
                } else {
                    self.renderer.stroke_elevation_round_rect(
                        brc,
                        R_CTRL,
                        p.control_border_top,
                        p.control_border_bottom,
                        1.0,
                    );
                }
                if pressed {
                    p.text_secondary
                } else {
                    p.text_primary
                }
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
            let label_w = estimate_text_width_dip(clean_label) * 1.08;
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
        let pressed = self.mouse_down && hov;
        if hov {
            let bg = if danger {
                D2D1_COLOR_F {
                    a: if pressed { 0.22 } else { 0.14 },
                    ..p.danger
                }
            } else if pressed {
                p.nav_pressed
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
        let pressed = self.mouse_down && hov;
        let radius = 14.0;
        if selected {
            if !p.ambient_waves {
                self.renderer.fill_round_rect(rc, radius, p.seg_pill_bg);
                self.renderer.stroke_round_rect(rc, radius, p.accent, 1.0);
                self.renderer.draw_text(
                    label,
                    rc,
                    &self.renderer.font_small,
                    p.text_primary,
                    true,
                    false,
                    true,
                );
            } else {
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
            }
        } else if is_create {
            let clean_label = strip_legacy_icon_prefix(label);
            if !p.ambient_waves {
                if pressed {
                    self.renderer.fill_round_rect(rc, radius, p.nav_pressed);
                } else if hov {
                    self.renderer.fill_round_rect(rc, radius, p.nav_hover);
                }
                self.renderer
                    .stroke_round_rect(rc, radius, p.control_border, 1.0);
                let icon_rc = rect(rc.left + 8.0, rc.top, rc.left + 22.0, rc.bottom);
                self.renderer.draw_text(
                    "\u{E710}",
                    icon_rc,
                    &self.renderer.font_icon_sm,
                    if hov { p.text_primary } else { p.text_secondary },
                    true,
                    false,
                    true,
                );
                self.renderer.draw_text(
                    clean_label,
                    rect(rc.left + 22.0, rc.top, rc.right - 8.0, rc.bottom),
                    &self.renderer.font_small,
                    if hov { p.text_primary } else { p.text_secondary },
                    false,
                    false,
                    true,
                );
            } else {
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
            }
        } else {
            self.renderer.fill_round_rect(
                rc,
                radius,
                if pressed {
                    p.control_pressed
                } else if hov {
                    p.control_hover
                } else {
                    p.control_bg
                },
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
    fn slider_row_switches_to_two_tier_on_narrow_width() {
        let wide = compute_slider_row_layout(20.0, 100.0, 620.0, 96.0, true, 54.0);
        assert!(!wide.two_tier);
        assert_eq!(wide.row_h, H_ROW);
        assert!(wide.track_right > wide.track_left + 160.0);
        assert!(wide.track_right <= 640.0 - 16.0 + 0.01);
        assert!(wide.value_rect.right < wide.track_left);

        let narrow = compute_slider_row_layout(20.0, 100.0, 360.0, 140.0, true, 54.0);
        assert!(narrow.two_tier);
        assert_eq!(narrow.row_h, 76.0);
        assert!(narrow.track_right > narrow.track_left + 40.0);
        assert!(narrow.value_rect.right <= 380.0 - 16.0 + 0.01);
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
