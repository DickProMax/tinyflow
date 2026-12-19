use super::*;

impl SettingsApp {
    /// System diagnostics, General preferences, Installation & About page (Spec 6.4).
    pub(super) fn draw_system_page(&mut self, x: f32, mut y: f32, w: f32) -> f32 {
        let p = self.palette;
        let s = tr(self.lang);

        // 1. Running Status (2x2 KPI grid + Monitor card or Offline InfoBar)
        // Include the glyph, gap and both insets even with full-width CJK labels.
        let diag_w = (estimate_text_width_dip(s.btn_copy_diag) + 56.0).max(132.0);
        self.renderer.draw_text(
            s.sec_telemetry,
            rect(x, y, x + w - diag_w - SP_2, y + H_CTRL),
            &self.renderer.font_heading,
            p.text_primary,
            false,
            false,
            true,
        );
        self.draw_button_v2(
            rect(x + w - diag_w, y, x + w, y + H_CTRL),
            Some("\u{E8C8}"),
            s.btn_copy_diag,
            ButtonKind::Secondary,
            Action::CopyDiagnostics,
        );
        y += H_CTRL + SP_2;
        if let Some(tele) = &self.telemetry {
            let kpis = [
                (
                    s.kpi_mem,
                    format!("RAM {:.1} MiB  ·  VRAM {:.1} MiB", tele.working_set_mb, tele.vram_mb),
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

            let cols = if w < 480.0 { 1usize } else { 2usize };
            let kw = if cols == 1 { w } else { (w - SP_2) * 0.5 };
            let kh = 56.0;
            let kpi_rows = if cols == 1 { 4 } else { 2 };
            for (i, (lbl, val)) in kpis.iter().enumerate() {
                let col = i % cols;
                let row = i / cols;
                let kx = x + col as f32 * (kw + SP_2);
                let ky = y + row as f32 * (kh + SP_2);
                let krc = rect(kx, ky, kx + kw, ky + kh);
                self.draw_card(krc);
                self.renderer.draw_text(
                    lbl,
                    rect(kx + SP_3, ky + 8.0, kx + kw - SP_3, ky + 24.0),
                    &self.renderer.font_caption,
                    p.text_secondary,
                    false,
                    false,
                    true,
                );
                self.renderer.draw_text_tabular(
                    val,
                    rect(kx + SP_3, ky + 26.0, kx + kw - SP_3, ky + 48.0),
                    if estimate_text_width_dip(val) + SP_4 > kw - SP_3 * 2.0 {
                        &self.renderer.font_small
                    } else {
                        &self.renderer.font_body_semi
                    },
                    p.text_primary,
                    false,
                    false,
                    true,
                );
            }
            y += kpi_rows as f32 * kh + (kpi_rows - 1) as f32 * SP_2 + SP_3;

            if let Some(m) = &tele.primary {
                // Keep the buttons stationary when the daemon goes to sleep or resumes.
                let left = x + SP_4;
                let right = x + w - SP_4;
                let btn_y = y + 54.0;
                let btn_bottom = btn_y + H_CTRL;
                let trim_x = right - (estimate_text_width_dip(s.btn_trim) + 24.0).max(84.0);
                let reset_x = trim_x - SP_2 - (estimate_text_width_dip(s.btn_reattach) + 24.0).max(96.0);
                self.draw_card(rect(x, y, x + w, btn_bottom + SP_3));

                let active = matches!(m.state.as_str(), "Active" | "EcoThrottled");
                let has_size = m.video_w > 0 && m.video_h > 0;
                let mut status = localized_engine_state(self.lang, &m.state).to_owned();
                if m.width > 0 && m.height > 0 {
                    status.push_str(&format!("  ·  {}×{}", m.width, m.height));
                }
                if active && m.fps > 0.0 {
                    status.push_str(&format!("  ·  {:.1} fps", m.fps));
                }
                if active && has_size {
                    status.push_str("  ·  ");
                    status.push_str(if m.hw_decode { s.hw_decode_ok } else { s.sw_decode_warn });
                }
                self.renderer.fill_circle(left + 4.0, y + 19.0, 3.8, state_color(&p, &m.state));
                let text_x = left + 14.0;
                self.renderer.draw_text_tabular(
                    &status,
                    rect(text_x, y + 9.0, right, y + 29.0),
                    if estimate_text_width_dip(&status) + SP_4 > right - text_x {
                        &self.renderer.font_small
                    } else {
                        &self.renderer.font_body_semi
                    },
                    p.text_primary,
                    false,
                    false,
                    true,
                );
                let mut src_line = String::new();
                if m.video_path.is_empty() {
                    src_line.push_str(s.no_video_selected);
                } else {
                    if has_size {
                        src_line.push_str(&format!("{}×{}  ·  ", m.video_w, m.video_h));
                    }
                    let name = Path::new(&m.video_path).file_name().and_then(|n| n.to_str());
                    let available = right - text_x - estimate_text_width_dip(&src_line);
                    if estimate_text_width_dip(&m.video_path) > available {
                        src_line.push_str(name.unwrap_or(&m.video_path));
                    } else {
                        src_line.push_str(&m.video_path);
                    }
                }
                self.renderer.draw_text(
                    &src_line,
                    rect(text_x, y + 29.0, right, y + 49.0),
                    &self.renderer.font_small,
                    p.text_secondary,
                    false,
                    false,
                    true,
                );

                if active && m.render_path != "Idle" {
                    self.renderer.draw_text(
                        &m.render_path,
                        rect(text_x, btn_y, reset_x - SP_2, btn_bottom),
                        &self.renderer.font_caption,
                        p.text_secondary,
                        false,
                        false,
                        true,
                    );
                }
                self.draw_button_v2(
                    rect(reset_x, btn_y, trim_x - SP_2, btn_bottom),
                    None,
                    s.btn_reattach,
                    ButtonKind::Secondary,
                    Action::ReattachDesktop,
                );
                self.draw_button_v2(
                    rect(trim_x, btn_y, right, btn_bottom),
                    None,
                    s.btn_trim,
                    ButtonKind::Secondary,
                    Action::TrimVram,
                );
                y = btn_bottom + SP_3;
            }
        } else {
            y = self.draw_info_bar(
                x,
                y,
                w,
                InfoBarKind::Warn,
                s.daemon_offline_diag,
                Some((s.btn_start_engine, Action::StartDaemon)),
                None,
            );
        }
        y += SECTION_GAP;

        // 2. General Card (Language, Theme, Layout, Autostart, Static Sync, Hotkeys)
        y = self.draw_section_label_v2(x, y, w, s.sec_general);
        let lang_opts = [
            (s.opt_lang_auto, LanguageSetting::Auto),
            ("中文", LanguageSetting::Zh),
            ("日本語", LanguageSetting::Ja),
            ("EN", LanguageSetting::En),
            ("ES", LanguageSetting::Es),
            ("FR", LanguageSetting::Fr),
        ];
        let lang_labels = [s.opt_lang_auto, "中文", "日本語", "EN", "ES", "FR"];
        let theme_opts = [
            (s.opt_theme_win11, UiThemeStyle::Win11),
            (s.opt_theme_warm, UiThemeStyle::Warm),
            (s.opt_theme_ocean, UiThemeStyle::Ocean),
            (s.opt_theme_custom, UiThemeStyle::Custom),
        ];
        let theme_labels = [
            s.opt_theme_win11,
            s.opt_theme_warm,
            s.opt_theme_ocean,
            s.opt_theme_custom,
        ];
        let layout_opts = [
            (s.opt_layout_grid, UiLayout::Grid),
            (s.opt_layout_list, UiLayout::List),
        ];
        let layout_labels = [s.opt_layout_grid, s.opt_layout_list];

        let h_lang = measure_settings_segmented_row_height(w, s.lbl_language, true, false, false, &lang_labels);
        let h_theme = measure_settings_segmented_row_height(w, s.lbl_ui_theme, true, false, false, &theme_labels);
        let show_custom_theme = self.config.ui_theme == UiThemeStyle::Custom;
        let custom_box_h = if show_custom_theme {
            if w < 540.0 { 228.0 } else { 194.0 }
        } else {
            0.0
        };
        let h_layout = measure_settings_segmented_row_height(w, s.lbl_ui_layout, true, false, false, &layout_labels);
        let gen_h = h_lang + h_theme + custom_box_h + h_layout + H_ROW * 3.0;

        self.draw_card(rect(x, y, x + w, y + gen_h));
        let mut gy = self.draw_settings_segmented_row(
            x,
            y,
            w,
            Some("\u{E774}"),
            s.lbl_language,
            "",
            "",
            &lang_opts,
            self.config.language,
            true,
            Action::SetLanguage,
        );
        gy = self.draw_settings_segmented_row(
            x,
            gy,
            w,
            Some("\u{E790}"),
            s.lbl_ui_theme,
            "",
            "",
            &theme_opts,
            self.config.ui_theme,
            true,
            Action::SetUiTheme,
        );
        if show_custom_theme {
            self.draw_custom_theme_row(x, gy, w, custom_box_h);
            gy += custom_box_h;
            self.draw_row_divider(x, gy, w);
        }
        gy = self.draw_settings_segmented_row(
            x,
            gy,
            w,
            Some("\u{E80A}"),
            s.lbl_ui_layout,
            "",
            "",
            &layout_opts,
            self.config.ui_layout,
            true,
            Action::SetUiLayout,
        );
        gy = self.draw_settings_toggle_row(
            x,
            gy,
            w,
            Some("\u{E7E8}"),
            s.tog_autostart,
            "",
            "",
            self.config.autostart,
            self.toggle_anim_progress(TOGGLE_ID_AUTOSTART, self.config.autostart),
            true,
            Action::ToggleAutostart,
        );
        gy = self.draw_settings_toggle_row(
            x,
            gy,
            w,
            Some("\u{E8B9}"),
            s.tog_static_sync,
            "",
            "",
            self.config.sync_static_wallpaper,
            self.toggle_anim_progress(TOGGLE_ID_STATIC_SYNC, self.config.sync_static_wallpaper),
            true,
            Action::ToggleSyncStatic,
        );
        let _ = self.draw_settings_toggle_row(
            x,
            gy,
            w,
            Some("\u{E765}"),
            s.tog_hotkeys,
            "",
            s.sub_hotkeys,
            self.config.hotkeys_enabled,
            self.toggle_anim_progress(TOGGLE_ID_HOTKEYS, self.config.hotkeys_enabled),
            false,
            Action::ToggleHotkeys,
        );
        y += gen_h + SECTION_GAP;

        // 3. Installation Card
        y = self.draw_section_label_v2(x, y, w, s.sec_install);
        let (status_dot, status_text, install_path, is_installed) = match &self.install_status {
            InstallStatus::InstalledAndRunningFromInstallDir => (
                p.status_active,
                s.st_installed,
                Some(crate::install::installed_exe_path().display().to_string()),
                true,
            ),
            InstallStatus::InstalledElsewhere(p_exe) => (
                p.status_eco,
                s.st_installed_elsewhere,
                Some(p_exe.display().to_string()),
                false,
            ),
            InstallStatus::PortableInDownloads => (p.status_eco, s.st_portable_dl, None, false),
            InstallStatus::Portable => (p.status_paused, s.st_portable, None, false),
        };
        let inst_lbl = if is_installed {
            s.btn_repair_shortcuts
        } else {
            s.btn_install_now
        };
        let b_inst_w = (estimate_text_width_dip(inst_lbl) + 32.0).max(96.0);
        let b_open_w = (estimate_text_width_dip(s.btn_open_folder) + 24.0).clamp(88.0, 156.0);
        let b_rel_w = (estimate_text_width_dip(s.btn_check_update) + 24.0).clamp(88.0, 156.0);
        let btns_total_w = b_inst_w + b_open_w + b_rel_w + SP_2 * 2.0;
        let label_w = estimate_text_width_dip(status_text)
            .max(install_path.as_deref().map_or(0.0, estimate_text_width_dip));
        let inst_two_rows = label_w + SP_4 * 2.0 + 14.0 + SP_5 + btns_total_w > w;
        let status_h = if install_path.is_some() { 56.0 } else { H_ROW_COMPACT };
        let inst_h = if inst_two_rows {
            status_h + H_CTRL + SP_3
        } else {
            status_h.max(54.0)
        };

        self.draw_card(rect(x, y, x + w, y + inst_h));
        let title_cy = if install_path.is_some() {
            y + 18.0
        } else if inst_two_rows {
            y + status_h * 0.5
        } else {
            y + inst_h * 0.5
        };
        self.renderer
            .fill_circle(x + SP_4 + 4.0, title_cy, 3.8, status_dot);
        let status_r = if inst_two_rows {
            x + w - SP_4
        } else {
            x + w - SP_4 - btns_total_w - SP_3
        };
        self.renderer.draw_text(
            status_text,
            rect(x + SP_4 + 14.0, title_cy - 10.0, status_r, title_cy + 10.0),
            &self.renderer.font_body,
            p.text_primary,
            false,
            false,
            true,
        );
        if let Some(path) = install_path {
            self.renderer.draw_text(
                &path,
                rect(x + SP_4 + 14.0, y + 28.0, status_r, y + 48.0),
                &self.renderer.font_small,
                p.text_secondary,
                false,
                false,
                true,
            );
        }
        let inst_by = if inst_two_rows { y + status_h } else { y + (inst_h - H_CTRL) * 0.5 };
        let b1_x = x + w - SP_4 - btns_total_w;
        let b2_x = b1_x + b_inst_w + SP_2;
        let b3_x = b2_x + b_open_w + SP_2;
        let install_button = rect(b1_x, inst_by, b1_x + b_inst_w, inst_by + H_CTRL);
        if self.jobs.installing {
            self.renderer.fill_round_rect(install_button, R_CTRL, p.control_bg);
            self.renderer.draw_text(
                &format!("{inst_lbl}…"),
                install_button,
                &self.renderer.font_body,
                p.text_secondary,
                true,
                false,
                true,
            );
        } else {
            self.draw_button_v2(
                install_button,
                None,
                inst_lbl,
                if is_installed { ButtonKind::Secondary } else { ButtonKind::Primary },
                Action::InstallToMachine,
            );
        }
        self.draw_button_v2(
            rect(b2_x, inst_by, b2_x + b_open_w, inst_by + H_CTRL),
            None,
            s.btn_open_folder,
            ButtonKind::Secondary,
            Action::OpenInstallFolder,
        );
        self.draw_button_v2(
            rect(b3_x, inst_by, b3_x + b_rel_w, inst_by + H_CTRL),
            None,
            s.btn_check_update,
            ButtonKind::Secondary,
            Action::OpenReleases,
        );
        y += inst_h + SECTION_GAP;

        // 4. About / Credits Card
        y = self.draw_section_label_v2(x, y, w, s.sec_credits);
        let devs = [
            ("fUrUa", p.accent_start, s.btn_github_star, Action::OpenGithubStar),
            (
                "搞哥毛哥首席大技霸",
                p.accent_end,
                s.btn_share_project,
                Action::ShareProject,
            ),
        ];
        let stack_devs = w < 580.0;
        let dev_h = if stack_devs {
            SP_2 * 2.0 + 38.0 * 2.0 + SP_2
        } else {
            52.0
        };
        self.draw_card(rect(x, y, x + w, y + dev_h));

        let dev_col_w = if stack_devs {
            w - SP_4 * 2.0
        } else {
            (w - SP_4 * 2.0 - SP_2) * 0.5
        };
        for (i, (name, dot_col, btn_lbl, btn_act)) in devs.iter().enumerate() {
            let (dx, dy, pill_h) = if stack_devs {
                (x + SP_4, y + SP_2 + i as f32 * (38.0 + SP_2), 38.0)
            } else {
                (x + SP_4 + i as f32 * (dev_col_w + SP_2), y + 8.0, 36.0)
            };
            let pill = rect(dx, dy, dx + dev_col_w, dy + pill_h);
            self.renderer.fill_round_rect(pill, R_CTRL, p.control_bg);
            self.renderer
                .stroke_round_rect(pill, R_CTRL, p.control_border, 1.0);
            self.renderer
                .fill_circle(dx + SP_3, dy + pill_h * 0.5, 3.4, *dot_col);

            let btn_w = (estimate_text_width_dip(btn_lbl) + 22.0)
                .clamp(76.0, (dev_col_w - 84.0).max(76.0));
            let btn_x = dx + dev_col_w - btn_w - 6.0;
            self.renderer.draw_text(
                name,
                rect(dx + 22.0, dy, btn_x - SP_2, dy + pill_h),
                &self.renderer.font_body_semi,
                p.text_primary,
                false,
                false,
                true,
            );
            let btn_rc = rect(
                btn_x,
                dy + (pill_h - 26.0) * 0.5,
                btn_x + btn_w,
                dy + (pill_h + 26.0) * 0.5,
            );
            self.draw_button_v2(btn_rc, None, btn_lbl, ButtonKind::Secondary, btn_act.clone());
        }

        y + dev_h + SP_2
    }

    pub(super) fn apply_theme_live(&mut self) {
        self.palette = ThemePalette::from_config(self.config.ui_theme, self.config.custom_theme);
        apply_win11_mica(self.hwnd, self.palette.dark);
    }

    pub(super) fn focus_custom_color_input(&mut self, field: CustomColorField) {
        if self.cover.input_focused {
            self.commit_cover_input();
        }
        if self.custom_theme.input_focused.is_some() && self.custom_theme.input_focused != Some(field) {
            self.commit_custom_color_input();
        }
        let rgb = match field {
            CustomColorField::Accent => self.config.custom_theme.accent_rgb,
            CustomColorField::Surface => self.config.custom_theme.surface_rgb,
        };
        self.custom_theme.edit_target = field;
        self.custom_theme.input_focused = Some(field);
        self.custom_theme.input_prev_rgb = rgb;
        self.custom_theme.input_buf = format!("{:06X}", rgb & 0x00FF_FFFF);
        self.custom_theme.input_replace_on_type = true;
        self.overlays.active_info = None;
        self.request_repaint();
    }

    pub(super) fn commit_custom_color_input(&mut self) {
        let Some(field) = self.custom_theme.input_focused.take() else {
            return;
        };
        self.custom_theme.input_replace_on_type = false;
        let parsed = parse_hex_rgb(&self.custom_theme.input_buf);
        self.custom_theme.input_buf.clear();
        let next_rgb = parsed.unwrap_or(self.custom_theme.input_prev_rgb);
        match field {
            CustomColorField::Accent => self.config.custom_theme.accent_rgb = next_rgb,
            CustomColorField::Surface => self.config.custom_theme.surface_rgb = next_rgb,
        }
        self.apply_theme_live();
        if next_rgb != self.custom_theme.input_prev_rgb {
            let msg = tr(self.lang).toast_saved;
            self.save_and_reload(msg);
        } else {
            self.request_repaint();
        }
    }

    pub(super) fn cancel_custom_color_input(&mut self) {
        let Some(field) = self.custom_theme.input_focused.take() else {
            return;
        };
        self.custom_theme.input_replace_on_type = false;
        self.custom_theme.input_buf.clear();
        match field {
            CustomColorField::Accent => self.config.custom_theme.accent_rgb = self.custom_theme.input_prev_rgb,
            CustomColorField::Surface => self.config.custom_theme.surface_rgb = self.custom_theme.input_prev_rgb,
        }
        self.apply_theme_live();
        self.request_repaint();
    }

    pub(super) fn draw_custom_theme_row(&mut self, x: f32, y: f32, w: f32, _row_h: f32) {
        const PRESETS: [(u32, u32); 7] = [
            (0x8AB4F8, 0x1B1D22), // Antigravity Cobalt
            (0x10B981, 0x0F1E1A), // Emerald Mint
            (0xA78BFA, 0x1A1728), // Violet Nebula
            (0xFB7185, 0x24161B), // Rose Quartz
            (0xF59E0B, 0x211B12), // Amber Gold
            (0x22D3EE, 0x0E1D23), // Cyan Tide
            (0xE2E8F0, 0x16181D), // Monochrome Frost
        ];

        let p = self.palette;
        let s = tr(self.lang);
        let left = x + SP_4;
        let right = x + w - SP_4;

        // Top line: title + circled `(i)` on left; Auto / Dark / Light segmented switch on right
        let mode_opts = [
            (s.opt_mode_auto, CustomThemeMode::Auto),
            (s.opt_mode_dark, CustomThemeMode::Dark),
            (s.opt_mode_light, CustomThemeMode::Light),
        ];
        let mode_labels = [s.opt_mode_auto, s.opt_mode_dark, s.opt_mode_light];
        let mode_w = measure_segmented_width(&mode_labels);
        let title_x = left + 28.0;
        let title_max_r = (right - mode_w - SP_3 - 24.0).max(title_x + 40.0);
        self.renderer.draw_text(
            s.lbl_custom_theme,
            rect(title_x, y + 6.0, title_max_r, y + 36.0),
            &self.renderer.font_body_semi,
            p.text_primary,
            false,
            false,
            true,
        );
        let info_cx = (title_x + estimate_text_width_dip(s.lbl_custom_theme) + 12.0)
            .min(right - mode_w - SP_3 - 10.0);
        self.draw_info_button(info_cx, y + 21.0, s.sub_custom_theme);
        self.draw_segmented(
            right,
            y + 21.0,
            &mode_opts,
            self.config.custom_theme.mode,
            Action::SetCustomThemeMode,
        );

        // Middle line: 7 two-tone circular presets + optional reset pill
        let swatch_cy = y + 54.0;
        let mut sx = title_x + 10.0;
        for (acc, surf) in PRESETS {
            let selected = self.config.custom_theme.accent_rgb == acc
                && self.config.custom_theme.surface_rgb == surf;
            let hit = rect(sx - 13.0, swatch_cy - 13.0, sx + 13.0, swatch_cy + 13.0);
            let hov = pt_in_rect(self.mouse_x, self.mouse_y, hit);
            if selected {
                self.renderer.stroke_circle(sx, swatch_cy, 12.0, p.accent, 1.8);
            } else if hov {
                self.renderer
                    .stroke_circle(sx, swatch_cy, 11.5, p.text_secondary, 1.0);
            }
            self.renderer
                .fill_circle(sx, swatch_cy, 9.5, rgb_u32(surf, 1.0));
            self.renderer
                .stroke_circle(sx, swatch_cy, 9.5, p.control_border, 0.9);
            self.renderer
                .fill_circle(sx, swatch_cy, 5.2, rgb_u32(acc, 1.0));
            self.hits.push(HitRegion {
                rect: hit,
                action: Action::SetCustomThemePreset(acc, surf),
            });
            sx += 28.0;
        }
        if self.config.custom_theme != CustomThemeSpec::default() {
            let rst_rc = rect(sx - 2.0, swatch_cy - 11.0, sx + 32.0, swatch_cy + 11.0);
            let rst_hov = pt_in_rect(self.mouse_x, self.mouse_y, rst_rc);
            self.renderer.fill_round_rect(
                rst_rc,
                R_CTRL,
                if rst_hov { p.nav_hover } else { p.control_bg },
            );
            self.renderer
                .stroke_round_rect(rst_rc, R_CTRL, p.control_border, 0.9);
            self.renderer.draw_text(
                "↺",
                rst_rc,
                &self.renderer.font_small,
                if rst_hov { p.accent } else { p.text_secondary },
                true,
                false,
                true,
            );
            self.hits.push(HitRegion {
                rect: rst_rc,
                action: Action::ResetCustomTheme,
            });
        }

        // Bottom line(s): Accent & Surface #RRGGBB hex inputs + 3-channel RGB gradient sliders
        let acc_lbl_w = (estimate_text_width_dip(s.lbl_custom_accent) + 18.0).clamp(48.0, 102.0);
        let surf_lbl_w = (estimate_text_width_dip(s.lbl_custom_surface) + 18.0).clamp(48.0, 102.0);
        let box_w = 114.0f32;
        if w < 540.0 {
            self.custom_theme.accent_rect = Some(self.draw_hex_color_box(
                title_x,
                y + 74.0,
                acc_lbl_w,
                box_w,
                s.lbl_custom_accent,
                CustomColorField::Accent,
                self.config.custom_theme.accent_rgb,
            ));
            self.custom_theme.surface_rect = Some(self.draw_hex_color_box(
                title_x,
                y + 106.0,
                surf_lbl_w,
                box_w,
                s.lbl_custom_surface,
                CustomColorField::Surface,
                self.config.custom_theme.surface_rgb,
            ));
        } else {
            self.custom_theme.accent_rect = Some(self.draw_hex_color_box(
                title_x,
                y + 74.0,
                acc_lbl_w,
                box_w,
                s.lbl_custom_accent,
                CustomColorField::Accent,
                self.config.custom_theme.accent_rgb,
            ));
            let col2_x = title_x + acc_lbl_w + box_w + 18.0;
            self.custom_theme.surface_rect = Some(self.draw_hex_color_box(
                col2_x,
                y + 74.0,
                surf_lbl_w,
                box_w,
                s.lbl_custom_surface,
                CustomColorField::Surface,
                self.config.custom_theme.surface_rgb,
            ));
        }

        // 3-channel R / G / B gradient bars targeting whichever color (`Accent` or `Surface`) is selected
        let target_rgb = match self.custom_theme.edit_target {
            CustomColorField::Accent => self.config.custom_theme.accent_rgb,
            CustomColorField::Surface => self.config.custom_theme.surface_rgb,
        };
        let r_ch = get_rgb_channel(target_rgb, 0);
        let g_ch = get_rgb_channel(target_rgb, 1);
        let b_ch = get_rgb_channel(target_rgb, 2);
        let y_rgb = if w < 540.0 { y + 140.0 } else { y + 108.0 };
        let track_left = title_x + 26.0;
        let track_right = (right - 44.0).max(track_left + 80.0);
        let val_rect_left = track_right + 10.0;
        let channels = [
            (
                0usize,
                SliderId::CustomColorR,
                "R",
                p.danger,
                r_ch,
                rgba(0, g_ch, b_ch, 1.0),
                rgba(128, g_ch, b_ch, 1.0),
                rgba(255, g_ch, b_ch, 1.0),
            ),
            (
                1usize,
                SliderId::CustomColorG,
                "G",
                p.status_active,
                g_ch,
                rgba(r_ch, 0, b_ch, 1.0),
                rgba(r_ch, 128, b_ch, 1.0),
                rgba(r_ch, 255, b_ch, 1.0),
            ),
            (
                2usize,
                SliderId::CustomColorB,
                "B",
                p.status_paused,
                b_ch,
                rgba(r_ch, g_ch, 0, 1.0),
                rgba(r_ch, g_ch, 128, 1.0),
                rgba(r_ch, g_ch, 255, 1.0),
            ),
        ];
        for (idx, sid, tag, tag_col, val, c0, c1, c2) in channels {
            let cy = y_rgb + idx as f32 * 26.0 + 13.0;
            self.renderer.draw_text(
                tag,
                rect(title_x, cy - 11.0, title_x + 18.0, cy + 11.0),
                &self.renderer.font_caption,
                tag_col,
                true,
                false,
                true,
            );
            let track_rc = rect(track_left, cy - 4.0, track_right, cy + 4.0);
            self.renderer
                .fill_round_rect_gradient(track_rc, 4.0, c0, c1, c2);
            self.renderer
                .stroke_round_rect(track_rc, 4.0, p.control_border, 0.8);

            let dragging = self.sliders.active == Some(sid);
            let hovered = self.sliders.hovered == Some(sid);
            let frac = if dragging {
                self.sliders.drag_frac.unwrap_or(val as f32 / 255.0)
            } else {
                val as f32 / 255.0
            }
            .clamp(0.0, 1.0);
            let thumb_x = track_left + frac * (track_right - track_left);

            let outer_r = if dragging || hovered { 8.5 } else { 7.8 };
            self.renderer.fill_circle(
                thumb_x,
                cy + 1.0,
                outer_r + 0.4,
                D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: if p.dark { 0.30 } else { 0.14 },
                },
            );
            self.renderer.fill_circle(
                thumb_x,
                cy,
                outer_r,
                if p.dark {
                    rgba(44, 47, 54, 1.0)
                } else {
                    rgba(255, 255, 255, 0.99)
                },
            );
            self.renderer.stroke_circle(
                thumb_x,
                cy,
                outer_r,
                if dragging { p.accent } else { p.control_strong_border },
                if dragging { 1.3 } else { 0.9 },
            );
            self.renderer
                .fill_circle(thumb_x, cy, if dragging { 4.2 } else { 4.8 }, rgb_u32(target_rgb, 1.0));

            let val_txt = format!("{val}");
            self.renderer.draw_text_tabular(
                &val_txt,
                rect(val_rect_left, cy - 11.0, right, cy + 11.0),
                if dragging {
                    &self.renderer.font_body_semi
                } else {
                    &self.renderer.font_small
                },
                if dragging { p.accent } else { p.text_secondary },
                false,
                true,
                true,
            );

            self.sliders.rgb[idx] = Some(SliderGeom {
                hit_rect: rect(track_left - 10.0, cy - 13.0, track_right + 10.0, cy + 13.0),
                track_left,
                track_right,
                min: 0,
                max: 255,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_hex_color_box(
        &mut self,
        x: f32,
        y: f32,
        lbl_w: f32,
        box_w: f32,
        label: &str,
        field: CustomColorField,
        rgb: u32,
    ) -> D2D_RECT_F {
        let p = self.palette;
        let box_h = 26.0f32;
        let is_target = self.custom_theme.edit_target == field;
        let lbl_rc = rect(x, y, x + lbl_w, y + box_h);
        if is_target {
            self.renderer
                .fill_circle(x + 4.0, y + box_h * 0.5, 3.0, p.accent);
        } else {
            self.renderer
                .stroke_circle(x + 4.0, y + box_h * 0.5, 3.0, p.control_border, 1.0);
        }
        self.renderer.draw_text(
            label,
            rect(x + 11.0, y, x + lbl_w, y + box_h),
            if is_target {
                &self.renderer.font_body_semi
            } else {
                &self.renderer.font_small
            },
            if is_target { p.text_primary } else { p.text_secondary },
            false,
            false,
            true,
        );
        self.hits.push(HitRegion {
            rect: lbl_rc,
            action: Action::SelectCustomColorTarget(field),
        });
        let input_rc = rect(x + lbl_w, y, x + lbl_w + box_w, y + box_h);
        let focused = self.custom_theme.input_focused == Some(field);
        let hov = self.overlays.card_menu.is_none() && pt_in_rect(self.mouse_x, self.mouse_y, input_rc);

        if focused {
            self.renderer.fill_round_rect(
                rect(
                    input_rc.left - 1.5,
                    input_rc.top - 1.5,
                    input_rc.right + 1.5,
                    input_rc.bottom + 1.5,
                ),
                R_CTRL + 1.5,
                D2D1_COLOR_F {
                    a: if p.dark { 0.22 } else { 0.16 },
                    ..p.accent
                },
            );
        }
        self.renderer.fill_round_rect(
            input_rc,
            R_CTRL,
            if focused {
                p.card_bg
            } else if hov {
                p.control_hover
            } else {
                p.control_bg
            },
        );
        self.renderer.stroke_round_rect(
            input_rc,
            R_CTRL,
            if focused || is_target {
                p.accent
            } else if hov {
                p.text_secondary
            } else {
                p.control_border
            },
            if focused { 1.4 } else { 0.9 },
        );

        let swatch_rc = rect(input_rc.left + 6.0, input_rc.top + 6.0, input_rc.left + 20.0, input_rc.bottom - 6.0);
        self.renderer
            .fill_round_rect(swatch_rc, 3.0, rgb_u32(rgb, 1.0));
        self.renderer
            .stroke_round_rect(swatch_rc, 3.0, p.control_border, 0.8);

        self.renderer.fill_round_rect(
            rect(input_rc.left + 25.0, input_rc.top + 6.0, input_rc.left + 26.0, input_rc.bottom - 6.0),
            0.5,
            p.control_border,
        );
        self.renderer.draw_text(
            "#",
            rect(input_rc.left + 28.0, input_rc.top, input_rc.left + 40.0, input_rc.bottom),
            &self.renderer.font_caption,
            p.text_secondary,
            true,
            false,
            true,
        );

        let val_rc = rect(input_rc.left + 39.0, input_rc.top + 2.0, input_rc.right - 6.0, input_rc.bottom - 2.0);
        let display_val = if focused {
            if self.custom_theme.input_replace_on_type {
                self.custom_theme.input_buf.clone()
            } else {
                format!("{}|", self.custom_theme.input_buf)
            }
        } else {
            format!("{:06X}", rgb & 0x00FF_FFFF)
        };
        if focused && self.custom_theme.input_replace_on_type {
            self.renderer.fill_round_rect(
                rect(val_rc.left + 2.0, val_rc.top + 2.0, val_rc.right - 2.0, val_rc.bottom - 2.0),
                3.0,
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
            if focused { p.accent } else { p.text_primary },
            false,
            false,
            true,
        );
        input_rc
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
            .overlays.active_info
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

}
