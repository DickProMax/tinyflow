use super::*;

fn menu_focus_index(
    items: &[CardMenuItem],
    selected: Option<usize>,
    key: u16,
    busy: impl Fn(CardMenuCmd) -> bool,
) -> Option<usize> {
    let mut enabled = (0..items.len()).filter(|&i| {
        let item = &items[i];
        !item.disabled && item.cmd.is_some_and(|cmd| !busy(cmd))
    });
    match key {
        k if k == VK_HOME.0 => enabled.next(),
        k if k == VK_END.0 => enabled.next_back(),
        k if k == VK_UP.0 => enabled.clone()
            .rfind(|&i| selected.is_none_or(|cur| i < cur))
            .or_else(|| enabled.next_back()),
        k if k == VK_DOWN.0 => enabled.clone()
            .find(|&i| selected.is_none_or(|cur| i > cur))
            .or_else(|| enabled.next()),
        _ => selected,
    }
}

impl SettingsApp {
    pub(super) fn handle_menu_key(&mut self, vk: u16, repeated: bool) {
        let Some(menu) = self.overlays.card_menu.as_ref() else { return };
        if vk == VK_ESCAPE.0 {
            self.overlays.card_menu = None;
            self.last_hover_idx = None;
        } else if vk == VK_RETURN.0 && !repeated {
            let selected = menu.selected.and_then(|i| menu.items.get(i));
            if let Some(cmd) = selected.filter(|item| !item.disabled).and_then(|item| item.cmd) {
                self.handle_card_menu_cmd(cmd);
            }
        } else if [VK_UP.0, VK_DOWN.0, VK_HOME.0, VK_END.0].contains(&vk) {
            let next = menu_focus_index(&menu.items, menu.selected, vk, |cmd| self.card_command_busy(cmd));
            if let Some(menu) = self.overlays.card_menu.as_mut() {
                menu.selected = next;
                menu.confirm_cmd = None;
            }
        } else {
            return;
        }
        self.request_repaint();
    }

    /// Floating frosted popover anchored to the clicked `i` icon, rendered above all scrolled content.
    pub(super) fn draw_info_popover(&self, w: f32, h: f32) {
        let Some((ref text, ax, ay)) = self.overlays.active_info else {
            return;
        };
        let p = self.palette;
        let pop_w = (estimate_text_width_dip(text) + 28.0).clamp(180.0, (w - 28.0).min(380.0));
        let est_lines =
            ((estimate_text_width_dip(text) * 1.12 / (pop_w - 24.0)).ceil() as usize).clamp(1, 5);
        let pop_h = 18.0 + est_lines as f32 * 17.5;

        let left = (ax - 18.0).clamp(12.0, (w - pop_w - 12.0).max(12.0));
        let mut top = ay + 13.0;
        if top + pop_h > h - H_STATUS - 8.0 {
            top = (ay - pop_h - 13.0).max(8.0);
        }
        let pop_rc = rect(left, top, left + pop_w, top + pop_h);

        let shadow_rc = rect(left, top + 2.0, left + pop_w, top + pop_h + 4.0);
        self.renderer.fill_round_rect(
            shadow_rc,
            8.0,
            rgba(0, 0, 0, if p.dark { 0.36 } else { 0.14 }),
        );
        let bg = popover_bg_color(&p);
        self.renderer.fill_round_rect(pop_rc, 8.0, bg);
        self.renderer
            .stroke_round_rect(pop_rc, 8.0, p.accent, 1.1);
        self.renderer.draw_text(
            text,
            rect(left + 11.0, top + 7.0, left + pop_w - 11.0, top + pop_h - 7.0),
            &self.renderer.font_tooltip,
            p.text_primary,
            false,
            false,
            true,
        );
    }

    /// Floating glassmorphic card context menu styled identically to TinyFlow's current theme
    /// (Warm / Cool / Win11 Default, Light & Dark), rendered at top z-order above all cards.
    pub(super) fn draw_card_context_menu(&mut self, w: f32, h: f32) {
        let Some(menu) = self.overlays.card_menu.clone() else {
            return;
        };
        let p = self.palette;
        let s = tr(self.lang);

        const PAD_X: f32 = 5.0;
        const PAD_Y: f32 = 5.0;
        const ROW_H: f32 = 30.0;
        const SEP_H: f32 = 9.0;
        const FILE_H: f32 = 17.0;

        // Keep the extension and the variant suffix visible even on long names.
        let filename = Path::new(&menu.target_path)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let short_name;
        let filename = if estimate_text_width_dip(filename) > 270.0 {
            let prefix: String = filename.chars().take(8).collect();
            let tail = filename.char_indices().rev().nth(11).map_or(0, |(i, _)| i);
            short_name = format!("{prefix}…{}", &filename[tail..]);
            short_name.as_str()
        } else {
            filename
        };
        let confirmation = |cmd| match cmd {
            Some(CardMenuCmd::DeleteFile) => s.ctx_confirm_delete_file,
            Some(CardMenuCmd::DeleteGroup) => s.ctx_confirm_delete_group,
            Some(CardMenuCmd::CleanDerivedCopies) => s.ctx_confirm_clean_derived,
            _ => "",
        };

        let mut max_label_w = 0.0f32;
        let mut total_h = PAD_Y * 2.0;
        let mut focused_row = None;
        for (idx, item) in menu.items.iter().enumerate() {
            let row_start = total_h - PAD_Y * 2.0;
            if item.label.is_empty() {
                total_h += SEP_H;
            } else {
                total_h += ROW_H;
                // Keep the same target under the pointer on the second click.
                max_label_w = max_label_w
                    .max(estimate_text_width_dip(&item.label))
                    .max(estimate_text_width_dip(confirmation(item.cmd)));
                if item.cmd == Some(CardMenuCmd::DeleteFile) {
                    total_h += FILE_H;
                    max_label_w = max_label_w.max(estimate_text_width_dip(filename));
                }
            }
            if menu.selected == Some(idx) {
                focused_row = Some((row_start, total_h - PAD_Y * 2.0));
            }
        }
        let menu_w = (max_label_w + 30.0).clamp(168.0, (w - 20.0).min(316.0));
        let visible_h = total_h.min((h - H_TITLEBAR - H_STATUS - 10.0).max(64.0));
        let menu_rc = compute_card_menu_rect(menu.anchor_x, menu.anchor_y, menu_w, visible_h, w, h);
        let max_scroll = total_h - visible_h;
        let view_h = visible_h - 2.0 * PAD_Y;
        let mut scroll = menu.scroll_y.min(max_scroll);
        if let Some((start, end)) = focused_row {
            scroll = scroll.min(start).max(end - view_h).clamp(0.0, max_scroll);
        }

        if let Some(m) = self.overlays.card_menu.as_mut() {
            m.rect = menu_rc;
            m.scroll_y = scroll;
            m.max_scroll = max_scroll;
        }

        // Layered soft ambient drop shadow + glassmorphic themed card shell
        let shadow_outer = rect(
            menu_rc.left - 2.0,
            menu_rc.top + 3.0,
            menu_rc.right + 2.0,
            menu_rc.bottom + 7.0,
        );
        let shadow_inner = rect(
            menu_rc.left,
            menu_rc.top + 1.5,
            menu_rc.right,
            menu_rc.bottom + 3.5,
        );
        self.renderer.fill_round_rect(
            shadow_outer,
            R_OVERLAY + 1.5,
            rgba(0, 0, 0, if p.dark { 0.34 } else { 0.10 }),
        );
        self.renderer.fill_round_rect(
            shadow_inner,
            R_OVERLAY + 0.5,
            rgba(0, 0, 0, if p.dark { 0.30 } else { 0.12 }),
        );
        if p.ambient_waves {
            self.renderer
                .fill_glass(menu_rc, R_OVERLAY, popover_bg_color(&p), p.glass_rim);
            self.renderer.stroke_round_rect(
                menu_rc,
                R_OVERLAY,
                D2D1_COLOR_F {
                    a: if p.dark { 0.36 } else { 0.28 },
                    ..p.accent_start
                },
                1.0,
            );
        } else {
            self.renderer
                .fill_round_rect(menu_rc, R_OVERLAY, popover_bg_color(&p));
            self.renderer.stroke_round_rect(
                menu_rc,
                R_OVERLAY,
                if p.dark {
                    rgba(255, 255, 255, 0.09)
                } else {
                    rgba(0, 0, 0, 0.08)
                },
                1.0,
            );
        }

        let view = rect(menu_rc.left, menu_rc.top + PAD_Y, menu_rc.right, menu_rc.bottom - PAD_Y);
        let first_hit = self.hits.len();
        unsafe {
            self.renderer.dc.PushAxisAlignedClip(
                &view, windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_ALIASED,
            );
        }
        let mut cy = view.top - scroll;
        for (idx, item) in menu.items.iter().enumerate() {
            if item.label.is_empty() {
                let ly = cy + SEP_H * 0.5;
                self.renderer.draw_line(
                    menu_rc.left + 10.0,
                    ly,
                    menu_rc.right - 10.0,
                    ly,
                    p.divider,
                    1.0,
                );
                cy += SEP_H;
                continue;
            }

            let file_h = if item.cmd == Some(CardMenuCmd::DeleteFile) { FILE_H } else { 0.0 };
            let row_rc = rect(
                menu_rc.left + PAD_X,
                cy + 1.0,
                menu_rc.right - PAD_X,
                cy + ROW_H + file_h - 1.0,
            );
            let is_confirm_del = menu.confirm_cmd.is_some() && menu.confirm_cmd == item.cmd;
            let disabled = item.disabled || item.cmd.is_some_and(|cmd| self.card_command_busy(cmd));
            let hov = !disabled && menu.selected.map_or_else(
                || pt_in_rect(self.mouse_x, self.mouse_y, row_rc),
                |selected| selected == idx,
            );

            let text_color = if disabled {
                D2D1_COLOR_F {
                    a: 0.46,
                    ..p.text_secondary
                }
            } else if is_confirm_del {
                self.renderer.fill_round_rect(
                    row_rc,
                    6.0,
                    rgba(220, 38, 38, if hov { 0.96 } else { 0.88 }),
                );
                rgba(255, 255, 255, 1.0)
            } else if item.danger {
                if hov {
                    self.renderer.fill_round_rect(
                        row_rc,
                        6.0,
                        rgba(220, 38, 38, if p.dark { 0.24 } else { 0.13 }),
                    );
                    self.renderer
                        .stroke_round_rect(row_rc, 6.0, rgba(220, 38, 38, 0.45), 0.9);
                }
                p.danger
            } else if hov {
                self.renderer.fill_round_rect(
                    row_rc,
                    R_CTRL,
                    if p.ambient_waves { p.card_hover } else { p.nav_hover },
                );
                p.text_primary
            } else {
                p.text_primary
            };

            let display_label = if is_confirm_del {
                confirmation(item.cmd)
            } else {
                item.label.as_str()
            };
            if menu.selected == Some(idx) && !disabled {
                self.renderer.stroke_round_rect(row_rc, R_CTRL, p.accent, 1.2);
            }
            self.renderer.draw_text(
                display_label,
                rect(row_rc.left + 9.0, row_rc.top, row_rc.right - 9.0, row_rc.bottom - file_h),
                if is_confirm_del || (hov && !item.danger) {
                    &self.renderer.font_caption
                } else {
                    &self.renderer.font_small
                },
                text_color,
                false,
                false,
                true,
            );

            if file_h > 0.0 {
                self.renderer.draw_text(
                    filename,
                    rect(row_rc.left + 9.0, cy + ROW_H - 5.0, row_rc.right - 9.0, row_rc.bottom - 2.0),
                    &self.renderer.font_caption,
                    if disabled || is_confirm_del { text_color } else { p.text_secondary },
                    false,
                    false,
                    true,
                );
            }
            if !disabled {
                if let Some(cmd) = item.cmd {
                    self.hits.push(HitRegion {
                        rect: row_rc,
                        action: Action::CardMenuExec(cmd),
                    });
                }
            }
            cy += ROW_H + file_h;
        }
        unsafe { self.renderer.dc.PopAxisAlignedClip(); }
        clip_hit_regions_to_viewport(
            &mut self.hits, first_hit, view.left, view.top, view.right, view.bottom,
        );
        if max_scroll > 0.0 {
            let thumb_h = view_h * view_h / (total_h - 2.0 * PAD_Y);
            let top = view.top + scroll / max_scroll * (view_h - thumb_h);
            self.renderer.fill_round_rect(
                rect(view.right - 5.0, top, view.right - 2.0, top + thumb_h),
                1.5, p.text_tertiary,
            );
        }
    }

    /// Gentle, respectful open-source GitHub Star prompt modal shown once the user has
    /// accumulated >= 1 hour of active usage and opens the Settings window.
    pub(super) fn draw_star_prompt_modal(&mut self, w: f32, h: f32) {
        if !self.overlays.star_prompt_open {
            self.overlays.star_modal_rect = None;
            return;
        }
        let p = self.palette;
        let s = tr(self.lang);

        // Translucent backdrop scrim
        self.renderer.fill_round_rect(
            rect(0.0, 0.0, w, h),
            0.0,
            rgba(0, 0, 0, if p.dark { 0.56 } else { 0.34 }),
        );

        let mrc = compute_star_modal_rect(w, h);
        self.overlays.star_modal_rect = Some(mrc);
        let left = mrc.left;
        let top = mrc.top;
        let mw = mrc.right - mrc.left;

        // Elevated drop shadow + high-contrast themed surface
        self.renderer.fill_round_rect(
            rect(left, top + 4.0, mrc.right, mrc.bottom + 8.0),
            R_OVERLAY,
            rgba(0, 0, 0, if p.dark { 0.50 } else { 0.22 }),
        );
        self.renderer
            .fill_round_rect(mrc, R_OVERLAY, popover_bg_color(&p));
        self.renderer
            .stroke_round_rect(mrc, R_OVERLAY, p.accent, 1.25);

        // Top 3-stop gradient accent shimmer bar
        self.renderer.fill_round_rect_gradient(
            rect(left + 16.0, top, mrc.right - 16.0, top + 3.0),
            1.5,
            p.accent_start,
            p.accent_mid,
            p.accent_end,
        );

        // Header row: star emblem circle + open-source badge pill + close '×'
        let cx = left + 31.0;
        let cy = top + 28.0;
        self.renderer.fill_circle(cx, cy, 13.0, p.mint_soft);
        self.renderer.stroke_circle(cx, cy, 13.0, p.accent, 1.0);
        self.renderer.draw_text(
            "★",
            rect(cx - 13.0, cy - 13.0, cx + 13.0, cy + 13.0),
            &self.renderer.font_heading,
            p.accent,
            true,
            false,
            true,
        );

        let close_rc = rect(mrc.right - 34.0, top + 14.0, mrc.right - 12.0, top + 36.0);
        let close_hov = pt_in_rect(self.mouse_x, self.mouse_y, close_rc);
        if close_hov {
            self.renderer
                .fill_round_rect(close_rc, 6.0, p.control_bg);
        }
        self.renderer.draw_text(
            "×",
            close_rc,
            &self.renderer.font_heading,
            if close_hov {
                p.text_primary
            } else {
                p.text_secondary
            },
            true,
            false,
            true,
        );
        self.hits.push(HitRegion {
            rect: close_rc,
            action: Action::StarPromptLater,
        });

        let badge_max_w = (close_rc.left - (left + 52.0) - 8.0).max(100.0);
        let badge_w = (estimate_text_width_dip(s.star_modal_badge) + 18.0).min(badge_max_w);
        let badge_rc = rect(left + 52.0, top + 17.0, left + 52.0 + badge_w, top + 39.0);
        self.renderer.fill_round_rect(badge_rc, 11.0, p.control_bg);
        self.renderer
            .stroke_round_rect(badge_rc, 11.0, p.control_border, 0.9);
        self.renderer.draw_text(
            s.star_modal_badge,
            badge_rc,
            &self.renderer.font_caption,
            p.text_secondary,
            true,
            false,
            true,
        );

        // Title & respectful open-source body copy
        self.renderer.draw_text(
            s.star_modal_title,
            rect(left + 18.0, top + 48.0, mrc.right - 18.0, top + 72.0),
            &self.renderer.font_heading,
            p.text_primary,
            false,
            false,
            true,
        );
        self.renderer.draw_text(
            s.star_modal_body,
            rect(left + 18.0, top + 75.0, mrc.right - 18.0, top + 139.0),
            &self.renderer.font_tooltip,
            p.text_secondary,
            false,
            false,
            false,
        );

        // Subtle clickable GitHub repository URL pill
        let repo_rc = rect(left + 18.0, top + 142.0, mrc.right - 18.0, top + 164.0);
        let repo_hov = pt_in_rect(self.mouse_x, self.mouse_y, repo_rc);
        self.renderer.fill_round_rect(
            repo_rc,
            6.0,
            if repo_hov { p.mint_soft } else { p.control_bg },
        );
        self.renderer.stroke_round_rect(
            repo_rc,
            6.0,
            if repo_hov { p.accent } else { p.control_border },
            0.9,
        );
        self.renderer.draw_text(
            "github.com/DickProMax/tinyflow",
            repo_rc,
            &self.renderer.font_caption,
            p.accent,
            true,
            false,
            true,
        );
        self.hits.push(HitRegion {
            rect: repo_rc,
            action: Action::StarPromptAccept,
        });

        // Primary gradient CTA: "★ 前往 GitHub 点 Star"
        let cta_rc = rect(left + 18.0, top + 174.0, mrc.right - 18.0, top + 206.0);
        let cta_hov = pt_in_rect(self.mouse_x, self.mouse_y, cta_rc);
        if cta_hov {
            self.renderer.fill_round_rect_gradient(
                cta_rc,
                7.0,
                p.accent_hover_start,
                p.accent_hover_mid,
                p.accent_hover_end,
            );
        } else {
            self.renderer.fill_round_rect_gradient(
                cta_rc,
                7.0,
                p.accent_start,
                p.accent_mid,
                p.accent_end,
            );
        }
        self.renderer.draw_text(
            s.star_btn_go,
            cta_rc,
            &self.renderer.font_body_semi,
            p.accent_text,
            true,
            false,
            true,
        );
        self.hits.push(HitRegion {
            rect: cta_rc,
            action: Action::StarPromptAccept,
        });

        // Secondary quiet buttons: "稍后再说" | "不再提示"
        let sec_gap = 8.0;
        let sec_w = (mw - 36.0 - sec_gap) * 0.5;
        let sec_y1 = top + 212.0;
        let sec_y2 = top + 238.0;

        let later_rc = rect(left + 18.0, sec_y1, left + 18.0 + sec_w, sec_y2);
        let later_hov = pt_in_rect(self.mouse_x, self.mouse_y, later_rc);
        self.renderer.fill_round_rect(
            later_rc,
            6.0,
            if later_hov { p.card_hover } else { p.control_bg },
        );
        self.renderer
            .stroke_round_rect(later_rc, 6.0, p.control_border, 0.95);
        self.renderer.draw_text(
            s.star_btn_later,
            later_rc,
            &self.renderer.font_small,
            p.text_primary,
            true,
            false,
            true,
        );
        self.hits.push(HitRegion {
            rect: later_rc,
            action: Action::StarPromptLater,
        });

        let never_rc = rect(
            left + 18.0 + sec_w + sec_gap,
            sec_y1,
            mrc.right - 18.0,
            sec_y2,
        );
        let never_hov = pt_in_rect(self.mouse_x, self.mouse_y, never_rc);
        self.renderer.fill_round_rect(
            never_rc,
            6.0,
            if never_hov { p.card_hover } else { p.control_bg },
        );
        self.renderer
            .stroke_round_rect(never_rc, 6.0, p.control_border, 0.95);
        self.renderer.draw_text(
            s.star_btn_never,
            never_rc,
            &self.renderer.font_small,
            p.text_secondary,
            true,
            false,
            true,
        );
        self.hits.push(HitRegion {
            rect: never_rc,
            action: Action::StarPromptDismiss,
        });
    }

    pub(super) fn draw_status_bar(&self, w: f32, h: f32) {
        let p = self.palette;
        let s = tr(self.lang);
        let top = h - H_STATUS;
        self.renderer
            .fill_round_rect(rect(0.0, top, w, h), 0.0, p.status_bg);
        if p.ambient_waves {
            self.renderer.draw_gradient_line(
                0.0,
                top,
                w,
                top,
                D2D1_COLOR_F {
                    a: if p.dark { 0.38 } else { 0.28 },
                    ..p.accent_start
                },
                p.divider,
                1.0,
            );
        } else {
            self.renderer.draw_line(0.0, top, w, top, p.divider, 1.0);
        }

        let (right_text, over_budget) = if let Some(ref t) = self.telemetry {
            let total = t.working_set_mb + t.vram_mb;
            let over = total > crate::player::MEMORY_BUDGET_MB;
            let txt = if over {
                format!("RAM {:.0} MiB · VRAM {:.0} MiB (>256 MiB)", t.working_set_mb, t.vram_mb)
            } else {
                format!("RAM {:.0} MiB · VRAM {:.0} MiB", t.working_set_mb, t.vram_mb)
            };
            (txt, over)
        } else {
            (String::new(), false)
        };
        let right_w = if right_text.is_empty() {
            0.0
        } else {
            estimate_text_width_dip(&right_text) + 24.0
        };
        let left_max = (w - right_w - 16.0).max(160.0);

        if let Some(ref toast) = self.overlays.toast {
            let color = if self.overlays.toast_error { p.danger } else { p.mint_text };
            let icon = if self.overlays.toast_error { "\u{E7BA}" } else { "\u{E73E}" };
            self.renderer.draw_text(
                icon, rect(10.0, top, 26.0, h), &self.renderer.font_icon_sm,
                color, true, false, true,
            );
            self.renderer.draw_text(
                toast,
                rect(32.0, top, if self.overlays.toast_error { w - SP_4 } else { left_max }, h),
                &self.renderer.font_small,
                color,
                false,
                false,
                true,
            );
        } else {
            let (dot_color, left_text) = if let Some(ref t) = self.telemetry {
                let (st, path, fps, sw_fallback) = t
                    .primary
                    .as_ref()
                    .map(|m| {
                        let active_sw = m.video_w > 0
                            && !m.hw_decode
                            && (m.state == "Active" || m.state == "EcoThrottled");
                        (m.state.as_str(), m.render_path.as_str(), m.fps, active_sw)
                    })
                    .unwrap_or(("Idle", "Idle", 0.0, false));
                let dot = if sw_fallback {
                    p.status_paused
                } else {
                    state_color(&p, st)
                };
                let sw_tag = if sw_fallback { " · SW" } else { "" };
                let mut label = format!("{} · {}", localized_engine_state(self.lang, st), short_gpu_name(&t.adapter_name));
                if matches!(st, "Active" | "EcoThrottled") && fps > 0.0 {
                    label.push_str(&format!(" · {path} · {fps:.0} fps{sw_tag}"));
                }
                (dot, label)
            } else {
                (p.text_secondary, s.status_offline_bar.to_string())
            };
            if p.ambient_waves {
                self.renderer.fill_circle(
                    17.0,
                    top + H_STATUS * 0.5,
                    6.0,
                    D2D1_COLOR_F { a: 0.24, ..dot_color },
                );
            }
            self.renderer
                .fill_circle(17.0, top + H_STATUS * 0.5, 3.5, dot_color);
            self.renderer.draw_text_tabular(
                &left_text,
                rect(28.0, top, left_max, h),
                &self.renderer.font_small,
                p.text_secondary,
                false,
                false,
                true,
            );
        }

        if !right_text.is_empty() && !(self.overlays.toast.is_some() && self.overlays.toast_error) {
            self.renderer.draw_text_tabular(
                &right_text,
                rect(left_max + 8.0, top, w - SP_4, h),
                &self.renderer.font_small,
                if over_budget {
                    p.status_paused
                } else {
                    p.text_secondary
                },
                false,
                true,
                true,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrow_keys_wrap_around_separators_and_unavailable_commands() {
        let item = |cmd, disabled| CardMenuItem {
            label: String::new(),
            cmd,
            disabled,
            danger: false,
        };
        let items = [
            item(Some(CardMenuCmd::Apply), true),
            item(Some(CardMenuCmd::Reveal), false),
            item(None, false),
            item(Some(CardMenuCmd::DeleteFile), false),
            item(Some(CardMenuCmd::RemoveFromLibrary), false),
        ];
        let next = |selected, key| {
            menu_focus_index(&items, selected, key, |cmd| cmd == CardMenuCmd::DeleteFile)
        };
        assert_eq!(next(None, VK_DOWN.0), Some(1));
        assert_eq!(next(Some(1), VK_DOWN.0), Some(4));
        assert_eq!(next(Some(4), VK_DOWN.0), Some(1));
        assert_eq!(next(Some(1), VK_UP.0), Some(4));
        assert_eq!(next(Some(4), VK_HOME.0), Some(1));
        assert_eq!(next(None, VK_END.0), Some(4));
        assert_eq!(menu_focus_index(&items, None, VK_UP.0, |_| true), None);
    }
}
