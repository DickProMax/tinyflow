use super::*;

impl SettingsApp {
    fn draw_playback_modes(&mut self, x: f32, y: f32, w: f32) -> f32 {
        let s = tr(self.lang);
        let p = self.palette;
        let modes = [
            (PlaybackMode::LowUsage, "\u{E945}", s.opt_mode_low, s.mode_low_summary),
            (PlaybackMode::Balanced, "\u{E9D9}", s.opt_mode_balanced, s.mode_balanced_summary),
            (PlaybackMode::HighFidelity, "\u{E7F4}", s.opt_mode_fidelity, s.mode_fidelity_summary),
        ];
        let gap = 10.0;
        let width = (w - 2.0 * gap) / 3.0;
        let short_hint = matches!(self.lang, Lang::Zh | Lang::Ja) || width >= 210.0;
        let height = if short_hint && width >= 170.0 { 82.0 } else { 96.0 };
        for (i, (mode, icon, title, hint)) in modes.into_iter().enumerate() {
            let left = x + i as f32 * (width + gap);
            let bounds = rect(left, y, left + width, y + height);
            let selected = self.config.playback_mode == mode;
            let hovered = pt_in_rect(self.mouse_x, self.mouse_y, bounds);
            self.draw_card(bounds);
            if selected || hovered {
                let alpha = match (selected, hovered, self.mouse_down) {
                    (_, true, true) => 0.20,
                    (true, true, _) => 0.16,
                    (true, _, _) => 0.11,
                    _ => 0.06,
                };
                self.renderer.fill_round_rect(bounds, R_CARD, D2D1_COLOR_F { a: alpha, ..p.accent });
                self.renderer.stroke_round_rect(
                    bounds, R_CARD,
                    D2D1_COLOR_F { a: if selected { 1.0 } else { 0.55 }, ..p.accent },
                    if selected { 1.5 } else { 1.0 },
                );
            }
            let title_color = if selected { p.accent } else { p.text_primary };
            self.renderer.draw_text(
                icon, rect(left + 11.0, y + 9.0, left + 29.0, y + 33.0),
                &self.renderer.font_icon, title_color, true, false, true,
            );
            self.renderer.draw_text(
                title, rect(left + 36.0, y + 9.0, bounds.right - 29.0, y + 33.0),
                &self.renderer.font_body_semi, title_color, false, false, true,
            );
            let cx = bounds.right - 18.0;
            if selected {
                self.renderer.fill_circle(cx, y + 21.0, 7.5, p.accent);
                self.renderer.draw_text(
                    "\u{E73E}", rect(cx - 7.0, y + 14.0, cx + 7.0, y + 28.0),
                    &self.renderer.font_icon_caption, p.accent_text, true, false, true,
                );
            } else {
                self.renderer.stroke_circle(cx, y + 21.0, 6.6, p.text_tertiary, 1.1);
            }
            self.renderer.draw_text(
                hint, rect(left + SP_3, y + 37.0, bounds.right - SP_3, bounds.bottom - 5.0),
                &self.renderer.font_tooltip, p.text_secondary, false, false, false,
            );
            self.hits.push(HitRegion { rect: bounds, action: Action::SetPlaybackMode(mode) });
        }
        y + height
    }

    /// Display & Pacing settings (Spec 6.2).
    pub(super) fn draw_playback_page(&mut self, x: f32, mut y: f32, w: f32) -> f32 {
        let s = tr(self.lang);

        let mode_y = self.draw_section_label_v2(x, y, w, s.lbl_playback_mode);
        self.draw_info_button(x + estimate_text_width_dip(s.lbl_playback_mode) + 20.0,
            (y + mode_y) * 0.5, s.sub_playback_mode);
        y = self.draw_playback_modes(x, mode_y, w) + SP_4;
        y = self.draw_section_label_v2(x, y, w, s.sec_pacing);
        let fps_opts = [
            ("24", 24u32),
            ("30", 30u32),
            ("60", 60u32),
            (s.opt_fps_native, 0u32),
        ];
        let fps_labels = ["24", "30", "60", s.opt_fps_native];
        let speed_opts = [
            ("0.5x", 50u32),
            ("0.75x", 75u32),
            ("1.0x", 100u32),
            ("1.25x", 125u32),
        ];
        let speed_labels = ["0.5x", "0.75x", "1.0x", "1.25x"];

        let h_fps = measure_settings_segmented_row_height(
            w,
            s.lbl_fps,
            true,
            false,
            !s.sub_fps.is_empty(),
            &fps_labels,
        );
        let h_speed = measure_settings_segmented_row_height(
            w,
            s.lbl_speed,
            true,
            false,
            !s.sub_speed.is_empty(),
            &speed_labels,
        );
        let card1_h = h_fps + h_speed;

        self.draw_card(rect(x, y, x + w, y + card1_h));
        let speed_y = self.draw_settings_segmented_row(
            x,
            y,
            w,
            Some("\u{EC4A}"),
            s.lbl_fps,
            "",
            s.sub_fps,
            &fps_opts,
            self.config.fps_cap,
            true,
            Action::SetFpsCap,
        );
        let _ = self.draw_settings_segmented_row(
            x,
            speed_y,
            w,
            Some("\u{E768}"),
            s.lbl_speed,
            "",
            s.sub_speed,
            &speed_opts,
            self.config.speed_percent,
            false,
            Action::SetSpeedPercent,
        );
        y += card1_h + SECTION_GAP;

        // Section 2: Display & Framing
        y = self.draw_section_label_v2(x, y, w, s.sec_display);
        let scale_opts = [
            (s.opt_cover, ScaleMode::Cover),
            (s.opt_contain, ScaleMode::Contain),
            (s.opt_stretch, ScaleMode::Stretch),
        ];
        let scale_labels = [s.opt_cover, s.opt_contain, s.opt_stretch];
        let dim_opts = [
            ("0%", 0u8),
            ("15%", 15u8),
            ("30%", 30u8),
            ("45%", 45u8),
            ("60%", 60u8),
        ];
        let dim_labels = ["0%", "15%", "30%", "45%", "60%"];

        let h_scale = measure_settings_segmented_row_height(
            w,
            s.lbl_scale,
            true,
            false,
            !s.sub_scale.is_empty(),
            &scale_labels,
        );
        let show_cover_box = self.config.scale_mode == ScaleMode::Cover
            && !self.config.video_path.is_empty();
        let cover_box_h = if show_cover_box { 92.0 } else { 0.0 };
        let h_dim = measure_settings_segmented_row_height(
            w,
            s.lbl_dim,
            true,
            false,
            !s.sub_dim.is_empty(),
            &dim_labels,
        );
        let card2_h = h_scale + cover_box_h + h_dim;

        self.draw_card(rect(x, y, x + w, y + card2_h));
        let mut ry = self.draw_settings_segmented_row(
            x,
            y,
            w,
            Some("\u{E7F4}"),
            s.lbl_scale,
            "",
            s.sub_scale,
            &scale_opts,
            self.config.scale_mode,
            true,
            Action::SetScaleMode,
        );
        if show_cover_box {
            self.draw_cover_framing_row(x, ry, w, cover_box_h);
            ry += cover_box_h;
            self.draw_row_divider(x, ry, w);
        }
        let _ = self.draw_settings_segmented_row(
            x,
            ry,
            w,
            Some("\u{E706}"),
            s.lbl_dim,
            "",
            s.sub_dim,
            &dim_opts,
            self.config.dim_percent,
            false,
            Action::SetDimPercent,
        );
        y += card2_h + SECTION_GAP;

        // Section 3: macOS-style Same-Timeline Dynamic Screensaver
        y = self.draw_section_label_v2(x, y, w, s.sec_screensaver);
        let ss_secs = self.config.screensaver_idle_secs;
        let ss_steps = (ss_secs + SCREENSAVER_IDLE_STEP_SECS / 2) / SCREENSAVER_IDLE_STEP_SECS;
        let ss_dragging = self.sliders.active == Some(SliderId::ScreensaverIdle);
        let ss_visual_frac = if ss_dragging {
            self.sliders.drag_frac
                .unwrap_or_else(|| (ss_steps as f32 / SCREENSAVER_IDLE_MAX_STEPS as f32).clamp(0.0, 1.0))
        } else {
            (ss_steps as f32 / SCREENSAVER_IDLE_MAX_STEPS as f32).clamp(0.0, 1.0)
        };
        let ss_val_label = format_screensaver_delay(ss_secs, s.opt_off);
        // Constant width (independent of current value) so track and text never jump horizontally.
        let ss_val_w = estimate_text_width_dip(s.opt_off)
            .max(estimate_text_width_dip("30.0m"))
            + 6.0;
        let h_ss_idle = measure_settings_slider_row_height(
            w,
            s.lbl_screensaver_idle,
            true,
            false,
            !s.sub_screensaver_idle.is_empty(),
            ss_val_w,
        );
        let card3_h = h_ss_idle + H_ROW * 2.0;
        self.draw_card(rect(x, y, x + w, y + card3_h));
        let (ry3, ss_slider_geom) = self.draw_settings_slider_row(
            x,
            y,
            w,
            Some("\u{E708}"),
            s.lbl_screensaver_idle,
            "",
            s.sub_screensaver_idle,
            0,
            SCREENSAVER_IDLE_MAX_STEPS,
            ss_visual_frac,
            ss_steps == 0,
            &ss_val_label,
            ss_val_w,
            self.sliders.hovered == Some(SliderId::ScreensaverIdle),
            ss_dragging,
            true,
        );
        self.sliders.screensaver = Some(ss_slider_geom);
        let ry3_prev = self.draw_settings_toggle_row(
            x,
            ry3,
            w,
            Some("\u{E823}"),
            s.tog_screensaver_clock,
            "",
            s.sub_screensaver_clock,
            self.config.screensaver_show_clock,
            self.toggle_anim_progress(
                TOGGLE_ID_SCREENSAVER_CLOCK,
                self.config.screensaver_show_clock,
            ),
            true,
            Action::ToggleScreensaverClock,
        );
        let btn_w = (estimate_text_width_dip(s.btn_screensaver_preview) * 1.1 + 48.0).clamp(120.0, 220.0);
        let btn_rc = rect(
            x + w - SP_4 - btn_w,
            ry3_prev + (H_ROW - H_CTRL) * 0.5,
            x + w - SP_4,
            ry3_prev + (H_ROW + H_CTRL) * 0.5,
        );
        self.renderer.draw_text(
            "\u{E768}",
            rect(x + SP_4, ry3_prev, x + SP_4 + 18.0, ry3_prev + H_ROW),
            &self.renderer.font_icon,
            self.palette.text_secondary,
            true,
            false,
            true,
        );
        self.renderer.draw_text(
            s.lbl_screensaver_preview,
            rect(x + SP_4 + 28.0, ry3_prev, btn_rc.left - SP_3, ry3_prev + H_ROW),
            &self.renderer.font_body,
            self.palette.text_primary,
            false,
            false,
            true,
        );
        self.draw_button_v2(
            btn_rc,
            Some("\u{E768}"),
            s.btn_screensaver_preview,
            ButtonKind::Secondary,
            Action::PreviewScreensaver,
        );
        y += card3_h + SECTION_GAP;

        // Section 4: Transcode & Compression (stepless downward bitrate ratio + opt-in viewport crop)
        y = self.draw_section_label_v2(x, y, w, s.sec_transcode);
        let br_pct = self.config.transcode_bitrate_percent;
        let br_pos = bitrate_percent_to_slider_pos(br_pct);
        let br_dragging = self.sliders.active == Some(SliderId::TranscodeBitrate);
        let br_span = (BITRATE_SLIDER_AUTO - BITRATE_SLIDER_MIN) as f32;
        let br_step_frac = ((br_pos.saturating_sub(BITRATE_SLIDER_MIN)) as f32 / br_span).clamp(0.0, 1.0);
        let br_visual_frac = if br_dragging {
            self.sliders.drag_frac.unwrap_or(br_step_frac)
        } else {
            br_step_frac
        };
        let br_val_label = format_transcode_bitrate_pct(br_pct, s.opt_bitrate_auto);
        let br_val_w = estimate_text_width_dip(s.opt_bitrate_auto)
            .max(estimate_text_width_dip("95%"))
            + 6.0;
        let h_br = measure_settings_slider_row_height(
            w,
            s.lbl_transcode_bitrate,
            true,
            false,
            !s.sub_transcode_bitrate.is_empty(),
            br_val_w,
        );
        let card4_h = h_br + H_ROW;
        self.draw_card(rect(x, y, x + w, y + card4_h));
        let (ry4, br_slider_geom) = self.draw_settings_slider_row(
            x,
            y,
            w,
            Some("\u{E8B7}"),
            s.lbl_transcode_bitrate,
            "",
            s.sub_transcode_bitrate,
            BITRATE_SLIDER_MIN,
            BITRATE_SLIDER_AUTO,
            br_visual_frac,
            false,
            &br_val_label,
            br_val_w,
            self.sliders.hovered == Some(SliderId::TranscodeBitrate),
            br_dragging,
            true,
        );
        self.sliders.bitrate = Some(br_slider_geom);
        let _ = self.draw_settings_toggle_row(
            x,
            ry4,
            w,
            Some("\u{E7A8}"),
            s.tog_transcode_crop,
            "",
            s.sub_transcode_crop,
            self.config.transcode_crop_to_cover,
            self.toggle_anim_progress(TOGGLE_ID_TRANSCODE_CROP, self.config.transcode_crop_to_cover),
            false,
            Action::ToggleTranscodeCrop,
        );
        y + card4_h
    }

}
