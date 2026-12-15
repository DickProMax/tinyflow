use super::*;

impl SettingsApp {
    /// Power, Sleep & Occlusion, and Per-App Rules settings (Spec 6.3).
    pub(super) fn draw_power_page(&mut self, x: f32, mut y: f32, w: f32) -> f32 {
        let p = self.palette;
        let s = tr(self.lang);

        // Section 1: Power & Battery
        y = self.draw_section_label_v2(x, y, w, s.sec_power);
        let bat_opts = [
            (s.opt_bat_pause, BatteryPolicy::Pause),
            ("24", BatteryPolicy::Fps24),
            (s.opt_fps_rec, BatteryPolicy::Fps30),
            ("60", BatteryPolicy::Fps60),
            (s.opt_fps_native, BatteryPolicy::Native),
        ];
        let bat_labels = [
            s.opt_bat_pause,
            "24",
            s.opt_fps_rec,
            "60",
            s.opt_fps_native,
        ];
        let h_bat = measure_settings_segmented_row_height(
            w,
            s.lbl_battery,
            true,
            false,
            !s.sub_battery.is_empty(),
            &bat_labels,
        );
        let card1_h = h_bat + H_ROW * 3.0;
        self.draw_card(rect(x, y, x + w, y + card1_h));

        let mut ry = self.draw_settings_segmented_row(
            x,
            y,
            w,
            Some("\u{E83F}"),
            s.lbl_battery,
            "",
            s.sub_battery,
            &bat_opts,
            self.config.battery_policy,
            true,
            Action::SetBatteryPolicy,
        );
        ry = self.draw_settings_toggle_row(
            x,
            ry,
            w,
            Some("\u{EC02}"),
            s.tog_battery_saver,
            "",
            "",
            self.config.pause_on_battery_saver,
            self.toggle_anim_progress(TOGGLE_ID_BATTERY_SAVER, self.config.pause_on_battery_saver),
            true,
            Action::TogglePauseBatterySaver,
        );
        ry = self.draw_settings_toggle_row(
            x,
            ry,
            w,
            Some("\u{E7F4}"),
            s.tog_prefer_igpu,
            "",
            "",
            self.config.prefer_igpu,
            self.toggle_anim_progress(TOGGLE_ID_PREFER_IGPU, self.config.prefer_igpu),
            true,
            Action::TogglePreferIgpu,
        );
        let _ = self.draw_settings_toggle_row(
            x,
            ry,
            w,
            Some("\u{E945}"),
            s.tog_eco_qos,
            "",
            "",
            self.config.eco_qos,
            self.toggle_anim_progress(TOGGLE_ID_ECO_QOS, self.config.eco_qos),
            false,
            Action::ToggleEcoQos,
        );
        y += card1_h + SECTION_GAP;

        // Section 2: Smart Sleep & Occlusion
        y = self.draw_section_label_v2(x, y, w, s.sec_sleep);
        let occ_opts = [
            (s.opt_occ_smart, OcclusionMode::SmartPerMonitor),
            (s.opt_occ_max, OcclusionMode::MaximizedOnly),
            (s.opt_off, OcclusionMode::Never),
        ];
        let occ_labels = [s.opt_occ_smart, s.opt_occ_max, s.opt_off];
        let hib_opts = [
            ("5s", 5u32),
            ("15s", 15u32),
            ("30s", 30u32),
            ("60s", 60u32),
            (s.opt_off, 0u32),
        ];
        let hib_labels = ["5s", "15s", "30s", "60s", s.opt_off];

        let h_occ = measure_settings_segmented_row_height(
            w,
            s.lbl_occ,
            true,
            false,
            !s.sub_occ.is_empty(),
            &occ_labels,
        );
        let h_hib = measure_settings_segmented_row_height(
            w,
            s.lbl_hib_delay,
            true,
            false,
            !s.sub_hib_delay.is_empty(),
            &hib_labels,
        );
        let card2_h = h_occ + h_hib + H_ROW;
        self.draw_card(rect(x, y, x + w, y + card2_h));

        let mut ry2 = self.draw_settings_segmented_row(
            x,
            y,
            w,
            Some("\u{E708}"),
            s.lbl_occ,
            "",
            s.sub_occ,
            &occ_opts,
            self.config.occlusion_mode,
            true,
            Action::SetOcclusionMode,
        );
        ry2 = self.draw_settings_segmented_row(
            x,
            ry2,
            w,
            Some("\u{E823}"),
            s.lbl_hib_delay,
            "",
            s.sub_hib_delay,
            &hib_opts,
            self.config.hibernate_delay_secs,
            true,
            Action::SetHibernateDelay,
        );
        let _ = self.draw_settings_toggle_row(
            x,
            ry2,
            w,
            Some("\u{E7E8}"),
            s.tog_fs_hibernate,
            "",
            "",
            self.config.hibernate_on_fullscreen,
            self.toggle_anim_progress(TOGGLE_ID_FS_HIBERNATE, self.config.hibernate_on_fullscreen),
            false,
            Action::ToggleHibernateFullscreen,
        );
        y += card2_h + SECTION_GAP;

        // Section 3: Per-App Rules (Blacklist & Whitelist + Running Apps + .exe Picker)
        y = self.draw_section_label_v2(x, y, w, s.sec_app_rules);
        let bl_chips = self.build_app_rule_chips(true);
        let wl_chips = self.build_app_rule_chips(false);
        let flow_w = (w - SP_4 * 2.0).max(120.0);
        let bl_h = measure_chip_flow_height(flow_w, &bl_chips);
        let wl_h = measure_chip_flow_height(flow_w, &wl_chips);

        let pick_clean = strip_legacy_icon_prefix(s.btn_pick_exe);
        let pick_w = (estimate_text_width_dip(pick_clean) + 38.0).clamp(88.0, 152.0);
        let refresh_lbl = s
            .lbl_running_apps
            .trim_end_matches(':')
            .trim_end_matches('：')
            .trim();
        let refresh_w = (estimate_text_width_dip(refresh_lbl) + 38.0).clamp(88.0, 156.0);

        let bl_title_need = estimate_text_width_dip(s.lbl_blacklist) + 28.0;
        let bl_wrap = bl_title_need + pick_w + refresh_w + SP_4 * 2.0 + SP_2 * 2.0 > w;
        let bl_hdr_h = if bl_wrap { 40.0 + H_CTRL + SP_2 } else { 44.0 };

        let wl_title_need = estimate_text_width_dip(s.lbl_whitelist) + 28.0;
        let wl_wrap = wl_title_need + pick_w + SP_4 * 2.0 + SP_2 > w;
        let wl_hdr_h = if wl_wrap { 40.0 + H_CTRL + SP_2 } else { 44.0 };

        let block1_h = bl_hdr_h + bl_h + SP_4;
        let block2_h = wl_hdr_h + wl_h + SP_4;
        let card3_h = block1_h + block2_h;

        self.draw_card(rect(x, y, x + w, y + card3_h));

        // Sub-block 1: Blacklist
        let bl_title_r = if bl_wrap {
            x + w - SP_4
        } else {
            x + w - SP_4 - pick_w - refresh_w - SP_2 * 2.0
        };
        let bl_title_max = if s.sub_blacklist.is_empty() {
            bl_title_r
        } else {
            bl_title_r - 22.0
        };
        self.renderer.draw_text(
            s.lbl_blacklist,
            rect(x + SP_4, y + 10.0, bl_title_max.max(x + SP_4 + 40.0), y + 34.0),
            &self.renderer.font_body_semi,
            p.text_primary,
            false,
            false,
            true,
        );
        if !s.sub_blacklist.is_empty() {
            let bl_info_cx =
                (x + SP_4 + estimate_text_width_dip(s.lbl_blacklist) + 12.0).min(bl_title_r - 10.0);
            self.draw_info_button(bl_info_cx, y + 22.0, s.sub_blacklist);
        }
        let (bl_btn_y, bl_pick_x, bl_ref_x) = if bl_wrap {
            (y + 40.0, x + SP_4, x + SP_4 + pick_w + SP_2)
        } else {
            (
                y + 7.0,
                x + w - SP_4 - refresh_w - SP_2 - pick_w,
                x + w - SP_4 - refresh_w,
            )
        };
        self.draw_button_v2(
            rect(bl_pick_x, bl_btn_y, bl_pick_x + pick_w, bl_btn_y + H_CTRL),
            Some("\u{E710}"),
            s.btn_pick_exe,
            ButtonKind::Secondary,
            Action::PickBlacklistExe,
        );
        self.draw_button_v2(
            rect(bl_ref_x, bl_btn_y, bl_ref_x + refresh_w, bl_btn_y + H_CTRL),
            Some("\u{E72C}"),
            refresh_lbl,
            ButtonKind::Secondary,
            Action::RefreshRunningApps,
        );
        self.draw_chip_flow(x + SP_4, y + bl_hdr_h, flow_w, &bl_chips);

        // Divider between Blacklist & Whitelist
        let mid_y = y + block1_h;
        self.draw_row_divider(x, mid_y, w);

        // Sub-block 2: Whitelist
        let wl_title_r = if wl_wrap {
            x + w - SP_4
        } else {
            x + w - SP_4 - pick_w - SP_2
        };
        let wl_title_max = if s.sub_whitelist.is_empty() {
            wl_title_r
        } else {
            wl_title_r - 22.0
        };
        self.renderer.draw_text(
            s.lbl_whitelist,
            rect(
                x + SP_4,
                mid_y + 10.0,
                wl_title_max.max(x + SP_4 + 40.0),
                mid_y + 34.0,
            ),
            &self.renderer.font_body_semi,
            p.text_primary,
            false,
            false,
            true,
        );
        if !s.sub_whitelist.is_empty() {
            let wl_info_cx = (x + SP_4 + estimate_text_width_dip(s.lbl_whitelist) + 12.0)
                .min(wl_title_r - 10.0);
            self.draw_info_button(wl_info_cx, mid_y + 22.0, s.sub_whitelist);
        }
        let (wl_btn_y, wl_pick_x) = if wl_wrap {
            (mid_y + 40.0, x + SP_4)
        } else {
            (mid_y + 7.0, x + w - SP_4 - pick_w)
        };
        self.draw_button_v2(
            rect(wl_pick_x, wl_btn_y, wl_pick_x + pick_w, wl_btn_y + H_CTRL),
            Some("\u{E710}"),
            s.btn_pick_exe,
            ButtonKind::Secondary,
            Action::PickWhitelistExe,
        );
        self.draw_chip_flow(x + SP_4, mid_y + wl_hdr_h, flow_w, &wl_chips);

        y + card3_h
    }

    pub(super) fn build_app_rule_chips(&self, is_blacklist: bool) -> Vec<(String, bool, Action)> {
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

    pub(super) fn draw_chip_flow(
        &mut self,
        x: f32,
        y: f32,
        max_w: f32,
        chips: &[(String, bool, Action)],
    ) {
        let mut cx = x;
        let mut cy = y;
        let chip_h = 28.0;
        let gap = SP_2;

        for (label, active, action) in chips {
            let cw = chip_width_dip(label);
            if cx > x && cx + cw > x + max_w {
                cx = x;
                cy += chip_h + gap;
            }
            let crc = rect(cx, cy, cx + cw, cy + chip_h);
            self.draw_chip(crc, label, *active, false, action.clone());
            cx += cw + gap;
        }
    }

}
