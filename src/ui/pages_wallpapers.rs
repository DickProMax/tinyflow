use super::*;
use crate::player::transcode::WallpaperFamily;

pub(super) struct CardSelection<'a> {
    pub(super) path: &'a String,
    group_toggle_path: &'a String,
    group_order: Option<usize>,
    is_active: bool,
    is_missing: bool,
}

fn thumbnail_candidates<'a>(
    family: &'a WallpaperFamily,
    selected: &'a str,
) -> impl Iterator<Item = &'a str> {
    std::iter::once(selected).chain(
        family.members.iter()
            .map(|(_, path)| path.as_str())
            .filter(move |path| *path != selected),
    )
}

impl SettingsApp {
    pub(super) fn card_selection<'a>(&self, family: &'a WallpaperFamily) -> CardSelection<'a> {
        // Keep the exact checked-in member for removal, even when its file
        // disappeared or a different version of the same wallpaper is playing.
        let group_member = self.config.active_group_ref().and_then(|group| {
            group.videos.iter().enumerate().find_map(|(idx, video)| {
                family.members.iter()
                    .find(|(_, path)| path.eq_ignore_ascii_case(video))
                    .map(|(_, path)| (idx + 1, path))
            })
        });
        let preferred = &family.active_path;
        let is_active = family.is_active && !self.missing_paths.contains(preferred);
        let path = if is_active {
            preferred
        } else {
            group_member.map(|(_, path)| path)
                .into_iter()
                .chain(std::iter::once(preferred))
                .chain(family.members.iter().map(|(_, path)| path))
                .find(|path| !self.missing_paths.contains(*path))
                .unwrap_or(preferred)
        };
        CardSelection {
            path,
            group_toggle_path: group_member.map_or(path, |(_, member)| member),
            group_order: group_member.map(|(order, _)| order),
            is_active,
            is_missing: self.missing_paths.contains(path),
        }
    }

    pub(super) fn draw_wallpapers_page(&mut self, x: f32, mut y: f32, w: f32) -> f32 {
        let p = self.palette;
        let s = tr(self.lang);
        let families = self.config.wallpaper_families();

        // Subtitle: folded wallpaper count + optional Clean Missing button
        if !families.is_empty() {
            let count_lbl = s
                .lbl_library_count
                .replace("{n}", &families.len().to_string());
            let missing_n = self.missing_paths.len();
            if missing_n > 0 {
                let clean_lbl = format!("{} ({})", s.btn_clean_missing, missing_n);
                let clean_w = (estimate_text_width_dip(&clean_lbl) + 24.0).clamp(112.0, 190.0);
                self.renderer.draw_text(
                    &count_lbl,
                    rect(x, y - 8.0, x + w - clean_w - SP_2, y + 18.0),
                    &self.renderer.font_small,
                    p.text_secondary,
                    false,
                    false,
                    true,
                );
                self.draw_button_v2(
                    rect(x + w - clean_w, y - 10.0, x + w, y + 20.0),
                    None,
                    &clean_lbl,
                    ButtonKind::Secondary,
                    Action::CleanMissingVideos,
                );
                y += 26.0;
            } else {
                self.renderer.draw_text(
                    &count_lbl,
                    rect(x, y - 8.0, x + w, y + 14.0),
                    &self.renderer.font_small,
                    p.text_secondary,
                    false,
                    false,
                    true,
                );
                y += 20.0;
            }
        }

        // InfoBars: portable install, engine offline, oversize MP4 compression
        let show_install_banner = !self.config.dismiss_install_banner
            && matches!(
                self.install_status,
                InstallStatus::PortableInDownloads | InstallStatus::Portable
            );
        if show_install_banner {
            let tip = if self.install_status == InstallStatus::PortableInDownloads {
                s.banner_downloads
            } else {
                s.banner_portable
            };
            y = self.draw_info_bar(
                x,
                y,
                w,
                InfoBarKind::Info,
                tip,
                Some((s.btn_quick_install, Action::InstallToMachine)),
                Some(Action::DismissInstallBanner),
            ) + SP_2;
        }

        if self.telemetry.is_none() {
            y = self.draw_info_bar(
                x,
                y,
                w,
                InfoBarKind::Warn,
                s.daemon_offline_short,
                Some((s.btn_start_engine, Action::StartDaemon)),
                None,
            ) + SP_2;
        }

        if let Some(prompt) = self.overlays.oversize_prompt.as_ref().filter(|p| {
            !self.editing_group && p.applies_to(&self.config)
        }) {
            let target_tag = match prompt.preset {
                ImportResolution::P1440 => "2K",
                preset => preset.as_str(),
            };
            let filename = Path::new(&prompt.path).file_name()
                .and_then(|part| part.to_str()).unwrap_or(&prompt.path);
            let msg = format!(
                "{} · {} ({}×{} · {:.0} MB) · {} [{}]",
                s.banner_oversize_prefix,
                filename,
                prompt.info.width,
                prompt.info.height,
                prompt.info.size_bytes as f64 / (1024.0 * 1024.0),
                s.banner_oversize_suffix,
                target_tag,
            );
            y = self.draw_info_bar(
                x,
                y,
                w,
                InfoBarKind::Warn,
                &msg,
                (!self.video_job_busy())
                    .then_some((s.btn_make_compressed, Action::ConfirmCompressPrompt)),
                Some(Action::DismissCompressPrompt),
            ) + SP_2;
        }

        // Video Groups chip row
        let show_groups = !families.is_empty() || !self.config.groups.is_empty();
        let has_active_group = show_groups
            && !self.config.active_group.is_empty()
            && self.config.active_group_ref().is_some();

        if show_groups {
            let group_lbl_w = (estimate_text_width_dip(s.lbl_group_bar) + SP_3).clamp(48.0, 96.0);
            let chip_start_x = x + group_lbl_w + SP_3;
            let chip_max_x = x + w;
            let chip_h = 28.0f32;
            let chip_gap_x = SP_2;
            let chip_gap_y = 6.0f32;

            let mut chip_items: Vec<(String, Action, bool, bool)> = Vec::new();
            chip_items.push((
                s.lbl_group_single.to_string(),
                Action::SelectGroup(String::new()),
                !has_active_group,
                false,
            ));
            for g in &self.config.groups {
                chip_items.push((
                    format!("{} ({})", g.name, g.videos.len()),
                    Action::SelectGroup(g.name.clone()),
                    has_active_group && self.config.active_group == g.name,
                    false,
                ));
            }
            chip_items.push((
                s.btn_group_new.to_string(),
                Action::CreateGroup,
                false,
                true,
            ));

            self.renderer.draw_text(
                s.lbl_group_bar,
                rect(x, y, x + group_lbl_w, y + chip_h),
                &self.renderer.font_body_semi,
                p.text_primary,
                false,
                false,
                true,
            );

            let mut cx_chip = chip_start_x;
            let mut cy_chip = y;
            for (lbl, act, is_sel, is_new) in chip_items {
                let cw = if is_new {
                    let clean = strip_legacy_icon_prefix(&lbl);
                    (estimate_text_width_dip(clean) + 34.0).clamp(76.0, 176.0)
                } else {
                    (estimate_text_width_dip(&lbl) + 24.0).clamp(56.0, 176.0)
                };
                if cx_chip > chip_start_x && cx_chip + cw > chip_max_x {
                    cx_chip = chip_start_x;
                    cy_chip += chip_h + chip_gap_y;
                }
                let brc = rect(cx_chip, cy_chip, cx_chip + cw, cy_chip + chip_h);
                self.draw_chip(brc, &lbl, is_sel, is_new, act);
                cx_chip += cw + chip_gap_x;
            }
            y = cy_chip + chip_h + SP_3;
        }

        // Group Toolbar Card (only when a named group is active)
        if has_active_group {
            let inner_x = x + SP_4;
            let inner_w = (w - SP_4 * 2.0).max(200.0);

            let order_opts = [
                (s.opt_order_seq, PlaylistOrder::Sequential),
                (s.opt_order_rand, PlaylistOrder::Random),
            ];
            let order_lbl_w = estimate_text_width_dip(s.lbl_playlist_order) + SP_2;
            let order_seg_w = measure_segmented_width(&[s.opt_order_seq, s.opt_order_rand]);

            let triggers = [
                (s.opt_off, 0u32),
                (s.opt_on_video_end, PLAYLIST_ON_VIDEO_END),
                ("5m", 5u32),
                ("15m", 15u32),
                ("30m", 30u32),
                ("60m", 60u32),
                (s.opt_on_boot, PLAYLIST_ON_BOOT),
            ];
            let trig_lbl_w = estimate_text_width_dip(s.lbl_group_trigger) + 28.0;
            let trig_seg_w = measure_segmented_width(&[
                s.opt_off,
                s.opt_on_video_end,
                "5m",
                "15m",
                "30m",
                "60m",
                s.opt_on_boot,
            ]);

            let row1_inline = order_lbl_w + order_seg_w + SP_4 + trig_lbl_w + trig_seg_w <= inner_w;
            let trig_fits_with_lbl = trig_lbl_w + trig_seg_w <= inner_w;
            let row1_h = if row1_inline {
                H_ROW
            } else if trig_fits_with_lbl {
                38.0 + 38.0 + SP_1
            } else {
                38.0 + 24.0 + H_CTRL + SP_2
            };
            let edit_hint_h = if self.editing_group { 26.0 } else { 0.0 };
            let row2_h = 44.0f32;
            let row3_h = 34.0f32;
            let card_h = edit_hint_h + row1_h + row2_h + row3_h;
            let card_rc = rect(x, y, x + w, y + card_h);
            self.draw_card(card_rc);
            if self.editing_group {
                self.renderer
                    .stroke_round_rect(card_rc, R_CARD, p.accent, 1.5);
            }

            let mut cy = y;
            if self.editing_group {
                self.renderer.draw_text(
                    s.tip_group_pick_order,
                    rect(inner_x, cy + 4.0, inner_x + inner_w, cy + edit_hint_h),
                    &self.renderer.font_small,
                    p.accent,
                    false,
                    false,
                    true,
                );
                cy += edit_hint_h;
                self.draw_row_divider(x, cy, w);
            }

            let group_videos = self
                .config
                .active_group_ref()
                .map(|g| g.videos.clone())
                .unwrap_or_default();
            let strip_text = if group_videos.is_empty() {
                s.tip_group_pick_order.to_string()
            } else {
                let parts: Vec<String> = group_videos
                    .iter()
                    .enumerate()
                    .map(|(idx, vp)| {
                        let name = Path::new(vp)
                            .file_stem()
                            .and_then(|n| n.to_str())
                            .unwrap_or(vp);
                        format!("#{} {}", idx + 1, name)
                    })
                    .collect();
                let prefix = if self.config.playlist_order == PlaylistOrder::Random {
                    format!("🎲 {}", s.lbl_group_seq_prefix)
                } else {
                    s.lbl_group_seq_prefix.to_string()
                };
                format!("{}{}", prefix, parts.join("  →  "))
            };

            // Row 1: Order + Schedule segmented controls
            if row1_inline {
                let r1_cy = cy + H_ROW * 0.5;
                self.renderer.draw_text(
                    s.lbl_playlist_order,
                    rect(inner_x, cy, inner_x + order_lbl_w, cy + H_ROW),
                    &self.renderer.font_small,
                    p.text_secondary,
                    false,
                    false,
                    true,
                );
                self.draw_segmented(
                    inner_x + order_lbl_w + order_seg_w,
                    r1_cy,
                    &order_opts,
                    self.config.playlist_order,
                    Action::SetPlaylistOrder,
                );

                let trig_lbl_x = inner_x + inner_w - trig_seg_w - trig_lbl_w;
                self.renderer.draw_text(
                    s.lbl_group_trigger,
                    rect(trig_lbl_x, cy, trig_lbl_x + trig_lbl_w - 24.0, cy + H_ROW),
                    &self.renderer.font_small,
                    p.text_secondary,
                    false,
                    false,
                    true,
                );
                let info_cx = trig_lbl_x + estimate_text_width_dip(s.lbl_group_trigger) + 12.0;
                self.draw_info_button(info_cx, r1_cy, &strip_text);
                self.draw_segmented(
                    inner_x + inner_w,
                    r1_cy,
                    &triggers,
                    self.config.playlist_interval_mins,
                    Action::SetPlaylistInterval,
                );
            } else {
                let r1a_cy = cy + 20.0;
                self.renderer.draw_text(
                    s.lbl_playlist_order,
                    rect(inner_x, cy + 4.0, inner_x + order_lbl_w, cy + 36.0),
                    &self.renderer.font_small,
                    p.text_secondary,
                    false,
                    false,
                    true,
                );
                self.draw_segmented(
                    inner_x + inner_w,
                    r1a_cy,
                    &order_opts,
                    self.config.playlist_order,
                    Action::SetPlaylistOrder,
                );

                let r1b_y = cy + 38.0;
                if trig_fits_with_lbl {
                    let r1b_cy = r1b_y + 19.0;
                    self.renderer.draw_text(
                        s.lbl_group_trigger,
                        rect(inner_x, r1b_y, inner_x + trig_lbl_w - 24.0, r1b_y + 38.0),
                        &self.renderer.font_small,
                        p.text_secondary,
                        false,
                        false,
                        true,
                    );
                    let info_cx = inner_x + estimate_text_width_dip(s.lbl_group_trigger) + 12.0;
                    self.draw_info_button(info_cx, r1b_cy, &strip_text);
                    self.draw_segmented(
                        inner_x + inner_w,
                        r1b_cy,
                        &triggers,
                        self.config.playlist_interval_mins,
                        Action::SetPlaylistInterval,
                    );
                } else {
                    self.renderer.draw_text(
                        s.lbl_group_trigger,
                        rect(inner_x, r1b_y, inner_x + inner_w - 28.0, r1b_y + 22.0),
                        &self.renderer.font_small,
                        p.text_secondary,
                        false,
                        false,
                        true,
                    );
                    let info_cx = (inner_x + estimate_text_width_dip(s.lbl_group_trigger) + 12.0)
                        .min(inner_x + inner_w - 10.0);
                    self.draw_info_button(info_cx, r1b_y + 11.0, &strip_text);
                    let track_rc = rect(
                        inner_x,
                        r1b_y + 24.0,
                        inner_x + inner_w,
                        r1b_y + 24.0 + H_CTRL,
                    );
                    self.draw_segmented_equal(
                        track_rc,
                        &triggers,
                        self.config.playlist_interval_mins,
                        Action::SetPlaylistInterval,
                    );
                }
            }
            cy += row1_h;
            self.draw_row_divider(x, cy, w);

            // Row 2: [Play Group] [Next] [Edit Order / Done] ... [⋯]
            let btn_top = cy + (row2_h - H_CTRL) * 0.5;
            let btn_bot = btn_top + H_CTRL;
            let mut bx = inner_x;

            let play_clean = strip_legacy_icon_prefix(s.btn_group_play);
            let play_w = (estimate_text_width_dip(play_clean) + 42.0).clamp(96.0, 148.0);
            self.draw_button_v2(
                rect(bx, btn_top, bx + play_w, btn_bot),
                Some("\u{E768}"),
                s.btn_group_play,
                if self.editing_group {
                    ButtonKind::Secondary
                } else {
                    ButtonKind::Primary
                },
                Action::PlayActiveGroup,
            );
            bx += play_w + SP_2;

            let next_w = (estimate_text_width_dip(s.btn_next_now) + 28.0).clamp(78.0, 126.0);
            self.draw_button_v2(
                rect(bx, btn_top, bx + next_w, btn_bot),
                None,
                s.btn_next_now,
                ButtonKind::Secondary,
                Action::NextInGroup,
            );
            bx += next_w + SP_2;

            let (edit_icon, edit_lbl, edit_kind) = if self.editing_group {
                ("\u{E73E}", s.btn_group_done, ButtonKind::Primary)
            } else {
                ("\u{E70F}", s.btn_group_edit, ButtonKind::Secondary)
            };
            let edit_clean = strip_legacy_icon_prefix(edit_lbl);
            let edit_w = (estimate_text_width_dip(edit_clean) + 42.0).clamp(96.0, 152.0);
            self.draw_button_v2(
                rect(bx, btn_top, bx + edit_w, btn_bot),
                Some(edit_icon),
                edit_lbl,
                edit_kind,
                Action::ToggleGroupEditMode,
            );

            let more_rc = rect(inner_x + inner_w - 32.0, btn_top - 1.0, inner_x + inner_w, btn_top + 31.0);
            self.draw_icon_button(
                more_rc,
                "\u{E712}",
                false,
                Action::OpenGroupMenu(more_rc.right, more_rc.bottom + 2.0),
            );
            cy += row2_h;
            self.draw_row_divider(x, cy, w);

            // Row 3: single-line sequence summary + `i` popover trigger
            self.renderer.draw_text(
                &strip_text,
                rect(inner_x, cy, inner_x + inner_w - 28.0, cy + row3_h),
                &self.renderer.font_small,
                p.text_secondary,
                false,
                false,
                true,
            );
            self.draw_info_button(inner_x + inner_w - 10.0, cy + row3_h * 0.5, &strip_text);
            y += card_h + SP_4;
        }

        // Empty-library onboarding or grid/list
        if families.is_empty() {
            let card = rect(x, y, x + w, y + 220.0);
            self.draw_card(card);
            self.renderer.draw_text(
                s.onboard_title,
                rect(x + SP_5, y + 20.0, x + w - SP_5, y + 46.0),
                &self.renderer.font_title,
                p.text_primary,
                true,
                false,
                true,
            );
            self.renderer.draw_text(
                s.onboard_subtitle,
                rect(x + SP_5, y + 48.0, x + w - SP_5, y + 70.0),
                &self.renderer.font_body,
                p.text_secondary,
                true,
                false,
                true,
            );

            let steps = [
                (s.onboard_step1_t, s.onboard_step1_d),
                (s.onboard_step2_t, s.onboard_step2_d),
                (s.onboard_step3_t, s.onboard_step3_d),
            ];
            let sg = SP_3;
            let sw = (w - SP_5 * 2.0 - sg * 2.0) / 3.0;
            for (i, (st, sd)) in steps.iter().enumerate() {
                let sx = x + SP_5 + i as f32 * (sw + sg);
                let src = rect(sx, y + 84.0, sx + sw, y + 146.0);
                self.renderer.fill_round_rect(src, R_CARD, p.control_bg);
                self.renderer.draw_text(
                    st,
                    rect(sx + 10.0, y + 92.0, sx + sw - 10.0, y + 116.0),
                    &self.renderer.font_body_semi,
                    p.text_primary,
                    true,
                    false,
                    true,
                );
                self.renderer.draw_text(
                    sd,
                    rect(sx + 10.0, y + 118.0, sx + sw - 10.0, y + 140.0),
                    &self.renderer.font_small,
                    p.text_secondary,
                    true,
                    false,
                    true,
                );
            }

            let cta_w = 196.0;
            self.draw_button_v2(
                rect(
                    x + (w - cta_w) * 0.5,
                    y + 166.0,
                    x + (w + cta_w) * 0.5,
                    y + 166.0 + H_CTRL,
                ),
                Some("\u{E710}"),
                s.btn_pick_first,
                ButtonKind::Primary,
                Action::ImportVideo,
            );
            y += 232.0;
        } else if self.config.ui_layout == UiLayout::List {
            y = self.draw_wallpapers_list(x, y, w, &families);
        } else {
            y = self.draw_wallpapers_grid(x, y, w, &families);
        }

        y
    }

    /// The hit-test list already contains exactly the visible rows, in library order.
    /// Fill those first, then prefetch one row on either side for smooth scrolling.
    fn request_gallery_thumbnails(
        &mut self,
        families: &[crate::player::transcode::WallpaperFamily],
        columns: usize,
    ) {
        let items = &self.viewport.library_items;
        let (Some(first), Some(last)) = (items.first(), items.last()) else {
            return;
        };
        let start = first.index;
        let end = last.index + 1;
        let visible = &families[start..end];
        let below = &families[end..(end + columns).min(families.len())];
        let above = &families[start.saturating_sub(columns)..start];
        for family in visible.iter().chain(below).chain(above) {
            let selected = self.card_selection(family).path;
            for path in thumbnail_candidates(family, selected) {
                if !self.missing_paths.contains(path) && self.thumbs.request(path) {
                    break;
                }
            }
        }
    }

    fn draw_gallery_preview(
        &self, family: &WallpaperFamily, selected: &str, bounds: D2D_RECT_F, radius: f32,
    ) {
        for path in thumbnail_candidates(family, selected) {
            if self.missing_paths.contains(path) || self.thumbs.failed(path) {
                continue;
            }
            if !self.renderer.draw_thumbnail_rounded(path, bounds, radius, false, false) {
                self.renderer.fill_round_rect(bounds, radius, self.palette.control_bg);
                self.renderer.draw_text(
                    tr(self.lang).loading_thumb, bounds, &self.renderer.font_small,
                    self.palette.text_secondary, true, false, true,
                );
            }
            return;
        }
        self.renderer.fill_round_rect(bounds, radius, self.palette.control_bg);
        self.renderer.draw_text(
            "\u{E8B9}", bounds, &self.renderer.font_icon, self.palette.text_secondary,
            true, false, true,
        );
    }

    fn format_family_variant_badge(
        &self,
        fam: &crate::player::transcode::WallpaperFamily,
        path: &str,
    ) -> Option<String> {
        use crate::player::transcode::CopyVariantKind;
        let s = tr(self.lang);
        let derived_n = fam.derived_count();
        let kind = fam.members.iter()
            .find(|(_, member)| member.as_str() == path)
            .map_or(fam.active_kind, |(kind, _)| *kind);
        if kind.is_derived() {
            let tag = match kind {
                CopyVariantKind::OrigLowVram => s.ctx_variant_orig,
                CopyVariantKind::LegacyCopy => s.badge_copy,
                other => other.short_tag(),
            };
            let extra = fam.members.len().saturating_sub(1);
            if extra > 0 {
                Some(format!("{} · +{}", tag, extra))
            } else {
                Some(tag.to_string())
            }
        } else if derived_n > 0 {
            Some(format!("+{} {}", derived_n, s.badge_copy))
        } else {
            None
        }
    }

    pub(super) fn draw_wallpapers_list(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        families: &[crate::player::transcode::WallpaperFamily],
    ) -> f32 {
        let p = self.palette;
        let s = tr(self.lang);
        const ROW_H: f32 = 64.0;
        const THUMB_W: f32 = 96.0;
        const THUMB_H: f32 = 54.0;

        let list_h = (families.len() as f32 * ROW_H).max(ROW_H);
        let list_rc = rect(x, y, x + w, y + list_h);
        self.draw_card(list_rc);

        let (vp_top, vp_bottom) = self.viewport.body_bounds;
        let has_active_group =
            !self.config.active_group.is_empty() && self.config.active_group_ref().is_some();

        let drag_active = self
            .viewport.drag_wallpaper
            .as_ref()
            .filter(|d| d.active)
            .map(|d| (d.source_idx, d.target_idx));

        for (i, fam) in families.iter().enumerate() {
            let ry = y + i as f32 * ROW_H;
            if ry + ROW_H < vp_top - 4.0 || ry > vp_bottom + 4.0 {
                continue;
            }
            if i > 0 {
                self.draw_row_divider(x, ry, w);
            }

            let CardSelection {
                path, group_toggle_path, group_order, is_active, is_missing,
            } = self.card_selection(fam);
            let disp_path = &fam.display_path;
            let row_rc = rect(x + 4.0, ry + 3.0, x + w - 4.0, ry + ROW_H - 3.0);
            self.viewport.library_items.push(LibraryItemGeom {
                index: i,
                path: path.clone(),
                rect: row_rc,
            });
            let is_drag_src = drag_active.is_some_and(|(src, _)| src == i);
            let in_vp = self.mouse_y >= vp_top && self.mouse_y <= vp_bottom;
            let hovered = drag_active.is_none()
                && self.overlays.card_menu.is_none()
                && in_vp
                && pt_in_rect(self.mouse_x, self.mouse_y, row_rc);

            if is_drag_src {
                self.renderer.fill_round_rect(
                    row_rc,
                    R_CTRL,
                    rgba(148, 163, 184, if p.dark { 0.14 } else { 0.18 }),
                );
                self.renderer
                    .stroke_round_rect(row_rc, R_CTRL, p.accent, 1.5);
            } else if is_missing {
                self.renderer.fill_round_rect(
                    row_rc,
                    R_CTRL,
                    rgba(220, 38, 38, if p.dark { 0.13 } else { 0.08 }),
                );
            } else if is_active {
                self.renderer.fill_round_rect(
                    row_rc,
                    R_CTRL,
                    D2D1_COLOR_F {
                        a: if p.dark { 0.14 } else { 0.10 },
                        ..p.accent
                    },
                );
                self.renderer.fill_round_rect_gradient(
                    rect(x + 6.0, ry + 14.0, x + 9.0, ry + ROW_H - 14.0),
                    1.5,
                    p.accent_start,
                    p.accent_mid,
                    p.accent_end,
                );
            } else if hovered {
                self.renderer.fill_round_rect(row_rc, R_CTRL, p.nav_hover);
            }

            let thumb_x = x + SP_4;
            let thumb_y = ry + (ROW_H - THUMB_H) * 0.5;
            let thumb_rc = rect(thumb_x, thumb_y, thumb_x + THUMB_W, thumb_y + THUMB_H);
            if is_missing {
                self.renderer.fill_round_rect(
                    thumb_rc,
                    R_CTRL,
                    rgba(220, 38, 38, if p.dark { 0.22 } else { 0.14 }),
                );
                self.renderer.draw_text(
                    "!",
                    thumb_rc,
                    &self.renderer.font_title,
                    p.danger,
                    true,
                    false,
                    true,
                );
            } else {
                self.draw_gallery_preview(fam, path, thumb_rc, R_CTRL);
            }
            self.renderer.stroke_round_rect(
                thumb_rc,
                R_CTRL,
                if is_missing {
                    p.danger
                } else if is_active {
                    p.accent
                } else if group_order.is_some() {
                    p.mint_border
                } else {
                    p.control_border
                },
                if is_active || group_order.is_some() || is_missing {
                    1.5
                } else {
                    0.8
                },
            );

            self.hits.push(HitRegion {
                rect: row_rc,
                action: if self.editing_group && has_active_group && !is_missing {
                    Action::ToggleVideoInActiveGroup(group_toggle_path.clone())
                } else {
                    Action::ApplyVideo(path.clone())
                },
            });

            let mut right_cursor = x + w - SP_3;
            if is_missing {
                let del_rc = rect(right_cursor - 28.0, ry + 18.0, right_cursor, ry + 46.0);
                self.draw_icon_button(
                    del_rc,
                    "\u{E711}",
                    true,
                    Action::RemoveLibraryVideo(disp_path.clone()),
                );
                right_cursor -= 34.0;
            } else {
                let more_rc = rect(right_cursor - 28.0, ry + 18.0, right_cursor, ry + 46.0);
                if hovered || pt_in_rect(self.mouse_x, self.mouse_y, more_rc) {
                    self.draw_icon_button(
                        more_rc,
                        "\u{E712}",
                        false,
                        Action::OpenCardMenu(path.clone(), more_rc.right, more_rc.bottom + 2.0),
                    );
                } else {
                    self.renderer.draw_text(
                        "\u{E712}",
                        more_rc,
                        &self.renderer.font_icon,
                        p.text_secondary,
                        true,
                        false,
                        true,
                    );
                    self.hits.push(HitRegion {
                        rect: more_rc,
                        action: Action::OpenCardMenu(
                            path.clone(),
                            more_rc.right,
                            more_rc.bottom + 2.0,
                        ),
                    });
                }
                right_cursor -= 34.0;
            }

            if has_active_group && !is_missing {
                let grp_w = 56.0;
                let grp_rc = rect(right_cursor - grp_w, ry + 20.0, right_cursor, ry + 44.0);
                let grp_hov = self.overlays.card_menu.is_none()
                    && in_vp
                    && pt_in_rect(self.mouse_x, self.mouse_y, grp_rc);
                if let Some(ord) = group_order {
                    let lbl = format!("✓ #{}", ord);
                    self.renderer.fill_round_rect(
                        grp_rc,
                        R_INNER,
                        if grp_hov { p.accent } else { p.mint_start },
                    );
                    self.renderer.draw_text(
                        &lbl,
                        grp_rc,
                        &self.renderer.font_caption,
                        p.mint_on_fill,
                        true,
                        false,
                        true,
                    );
                    self.hits.push(HitRegion {
                        rect: grp_rc,
                        action: Action::ToggleVideoInActiveGroup(group_toggle_path.clone()),
                    });
                    right_cursor -= grp_w + SP_2;
                } else if self.editing_group || hovered || grp_hov {
                    if grp_hov {
                        self.renderer.fill_round_rect(grp_rc, R_INNER, p.accent);
                    } else {
                        self.renderer.fill_round_rect(grp_rc, R_INNER, p.control_bg);
                        self.renderer
                            .stroke_round_rect(grp_rc, R_INNER, p.control_border, 0.9);
                    }
                    self.renderer.draw_text(
                        s.btn_group_pick,
                        grp_rc,
                        &self.renderer.font_caption,
                        if grp_hov { p.accent_text } else { p.text_primary },
                        true,
                        false,
                        true,
                    );
                    self.hits.push(HitRegion {
                        rect: grp_rc,
                        action: Action::ToggleVideoInActiveGroup(group_toggle_path.clone()),
                    });
                    right_cursor -= grp_w + SP_2;
                }
            }

            if is_active && !is_missing {
                let act_w = (estimate_text_width_dip(s.badge_active) + 14.0).clamp(48.0, 70.0);
                let act_rc = rect(right_cursor - act_w, ry + 20.0, right_cursor, ry + 44.0);
                self.renderer.fill_round_rect(act_rc, R_INNER, p.accent);
                self.renderer.draw_text(
                    s.badge_active,
                    act_rc,
                    &self.renderer.font_caption,
                    p.accent_text,
                    true,
                    false,
                    true,
                );
                right_cursor -= act_w + SP_2;
            }

            if !is_missing {
                if let Some(variant_badge) = self.format_family_variant_badge(fam, path) {
                    let copy_w = (estimate_text_width_dip(&variant_badge) + 14.0).clamp(42.0, 118.0);
                    let copy_rc = rect(right_cursor - copy_w, ry + 20.0, right_cursor, ry + 44.0);
                    self.renderer.fill_round_rect(copy_rc, R_INNER, p.mint_soft);
                    self.renderer
                        .stroke_round_rect(copy_rc, R_INNER, p.accent, 0.85);
                    self.renderer.draw_text(
                        &variant_badge,
                        copy_rc,
                        &self.renderer.font_caption,
                        p.accent,
                        true,
                        false,
                        true,
                    );
                    right_cursor -= copy_w + SP_2;
                }
            }

            let text_l = thumb_rc.right + SP_3;
            let text_r = (right_cursor - SP_2).max(text_l + 60.0);
            let title = Path::new(path)
                .file_stem()
                .and_then(|n| n.to_str())
                .filter(|n| !n.is_empty())
                .unwrap_or(path);
            self.renderer.draw_text(
                title,
                rect(text_l, ry + 11.0, text_r, ry + 32.0),
                &self.renderer.font_body_semi,
                if is_missing { p.danger } else { p.text_primary },
                false,
                false,
                true,
            );

            let subtitle = if is_missing {
                format!("{}  ·  {}", s.badge_missing, disp_path)
            } else {
                self.media.request(path).map_or(s.loading_file_info, |d| &d.label).to_owned()
            };
            self.renderer.draw_text(
                &subtitle,
                rect(text_l, ry + 33.0, text_r, ry + 53.0),
                &self.renderer.font_small,
                p.text_secondary,
                false,
                false,
                true,
            );

            if let Some((src_idx, dst_idx)) = drag_active {
                if dst_idx == i && dst_idx != src_idx {
                    let bar_y = if dst_idx < src_idx {
                        ry - 1.5
                    } else {
                        ry + ROW_H - 1.5
                    };
                    self.renderer.fill_round_rect_gradient(
                        rect(x + 6.0, bar_y, x + w - 6.0, bar_y + 3.0),
                        1.5,
                        p.accent_start,
                        p.accent_mid,
                        p.accent_end,
                    );
                }
            }
        }

        self.request_gallery_thumbnails(families, 1);
        y + list_h + SP_3
    }

    pub(super) fn draw_wallpapers_grid(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        families: &[crate::player::transcode::WallpaperFamily],
    ) -> f32 {
        let p = self.palette;
        let s = tr(self.lang);
        let cols = (((w + SP_3) / (206.0 + SP_3)).floor() as usize).clamp(2, 6);
        let gap = SP_3;
        let card_w = (w - gap * (cols - 1) as f32) / cols as f32;
        let image_h = (card_w * 9.0 / 16.0).round();
        let card_h = image_h + 36.0;

        let (vp_top, vp_bottom) = self.viewport.body_bounds;
        let has_active_group =
            !self.config.active_group.is_empty() && self.config.active_group_ref().is_some();

        let drag_active = self
            .viewport.drag_wallpaper
            .as_ref()
            .filter(|d| d.active)
            .map(|d| (d.source_idx, d.target_idx));

        for (i, fam) in families.iter().enumerate() {
            let col = i % cols;
            let row = i / cols;
            let cx = x + col as f32 * (card_w + gap);
            let cy = y + row as f32 * (card_h + gap);
            if cy + card_h < vp_top - 4.0 || cy > vp_bottom + 4.0 {
                continue;
            }
            let CardSelection {
                path, group_toggle_path, group_order, is_active, is_missing,
            } = self.card_selection(fam);
            let disp_path = &fam.display_path;
            let crc = rect(cx, cy, cx + card_w, cy + card_h);
            self.viewport.library_items.push(LibraryItemGeom {
                index: i,
                path: path.clone(),
                rect: crc,
            });
            let is_drag_src = drag_active.is_some_and(|(src, _)| src == i);
            let in_vp = self.mouse_y >= vp_top && self.mouse_y <= vp_bottom;
            let hovered = drag_active.is_none()
                && self.overlays.card_menu.is_none()
                && in_vp
                && pt_in_rect(self.mouse_x, self.mouse_y, crc);

            self.renderer.fill_round_rect(
                crc, R_CARD, if hovered { p.card_hover } else { p.card_bg },
            );
            let inner = rect(cx + 2.0, cy + 2.0, cx + card_w - 2.0, cy + image_h);
            if is_missing {
                self.renderer.fill_round_rect(
                    inner, R_CARD - 1.0, rgba(220, 38, 38, if p.dark { 0.14 } else { 0.09 }),
                );
                self.renderer.draw_text(
                    s.badge_missing, inner, &self.renderer.font_body_semi, p.danger,
                    true, false, true,
                );
            } else {
                self.draw_gallery_preview(fam, path, inner, R_CARD - 1.0);
            }

            let fname = Path::new(path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(path);
            self.renderer.draw_text(
                fname,
                rect(cx + SP_3, inner.bottom, crc.right - SP_3, crc.bottom),
                &self.renderer.font_body,
                if is_missing { p.danger } else { p.text_primary },
                false, false, true,
            );
            if hovered && !is_missing {
                let meta = self.media.request(path).map_or(s.loading_file_info, |d| d.label.as_str());
                let tag_w = (estimate_text_width_dip(meta) + 18.0).min(card_w - 52.0);
                let tag = rect(cx + SP_2, inner.bottom - 30.0, cx + SP_2 + tag_w, inner.bottom - SP_2);
                self.renderer.fill_round_rect(tag, R_CTRL, rgba(8, 16, 30, 0.86));
                self.renderer.draw_text(
                    meta, tag, &self.renderer.font_small, rgba(248, 250, 252, 1.0),
                    true, false, true,
                );
            }

            // Top-left badge strip (`Playing` + folded variant pill)
            let mut left_badge_x = cx + 7.0;
            let top_badge_limit = if has_active_group {
                cx + card_w - 64.0
            } else if hovered {
                cx + card_w - 36.0
            } else {
                cx + card_w - 7.0
            };

            if is_active && !is_missing {
                let act_w = (estimate_text_width_dip(s.badge_active) + 12.0).clamp(44.0, 68.0);
                let badge = rect(
                    left_badge_x,
                    cy + 7.0,
                    (left_badge_x + act_w).min(top_badge_limit),
                    cy + 25.0,
                );
                self.renderer.fill_round_rect(badge, R_INNER, p.accent);
                self.renderer.draw_text(
                    s.badge_active,
                    badge,
                    &self.renderer.font_caption,
                    p.accent_text,
                    true,
                    false,
                    true,
                );
                left_badge_x = badge.right + 4.0;
            }

            if !is_missing {
                if let Some(variant_badge) = self.format_family_variant_badge(fam, path) {
                    let copy_w =
                        (estimate_text_width_dip(&variant_badge) + 12.0).clamp(36.0, card_w - 16.0);
                    let (copy_l, copy_t, copy_r, copy_b) =
                        if left_badge_x + copy_w <= top_badge_limit {
                            (left_badge_x, cy + 7.0, left_badge_x + copy_w, cy + 25.0)
                        } else {
                            (
                                cx + 7.0,
                                cy + 29.0,
                                (cx + 7.0 + copy_w).min(cx + card_w - 7.0),
                                cy + 47.0,
                            )
                        };
                    let copy_rc = rect(copy_l, copy_t, copy_r, copy_b);
                    self.renderer
                        .fill_round_rect(copy_rc, R_INNER, rgba(12, 22, 38, 0.84));
                    self.renderer
                        .stroke_round_rect(copy_rc, R_INNER, p.accent, 0.95);
                    self.renderer.draw_text(
                        &variant_badge,
                        copy_rc,
                        &self.renderer.font_caption,
                        rgba(248, 250, 252, 0.98),
                        true,
                        false,
                        true,
                    );
                }
            }

            if is_active && !is_missing && p.ambient_waves {
                let glow_rc = rect(
                    crc.left - 1.5,
                    crc.top - 1.5,
                    crc.right + 1.5,
                    crc.bottom + 1.5,
                );
                self.renderer.stroke_round_rect(
                    glow_rc,
                    R_CARD + 1.5,
                    D2D1_COLOR_F {
                        a: if p.dark { 0.24 } else { 0.18 },
                        ..p.accent
                    },
                    2.0,
                );
            }
            self.renderer.stroke_round_rect(
                crc,
                R_CARD,
                if is_missing {
                    p.danger
                } else if is_active {
                    p.accent
                } else if group_order.is_some() {
                    p.mint_border
                } else if hovered {
                    D2D1_COLOR_F { a: 0.65, ..p.accent }
                } else {
                    p.card_border
                },
                if is_active || is_missing || group_order.is_some() {
                    2.0
                } else {
                    1.0
                },
            );

            self.hits.push(HitRegion {
                rect: crc,
                action: if self.editing_group && has_active_group && !is_missing {
                    Action::ToggleVideoInActiveGroup(group_toggle_path.clone())
                } else {
                    Action::ApplyVideo(path.clone())
                },
            });

            if has_active_group && !is_missing {
                let grp_rc = rect(cx + card_w - 57.0, cy + 7.0, cx + card_w - 7.0, cy + 25.0);
                let grp_hov = self.overlays.card_menu.is_none()
                    && in_vp
                    && pt_in_rect(self.mouse_x, self.mouse_y, grp_rc);
                if let Some(ord) = group_order {
                    let lbl = format!("✓ #{}", ord);
                    self.renderer.fill_round_rect(
                        grp_rc,
                        R_INNER,
                        if grp_hov { p.accent } else { p.mint_start },
                    );
                    self.renderer.draw_text(
                        &lbl,
                        grp_rc,
                        &self.renderer.font_caption,
                        p.mint_on_fill,
                        true,
                        false,
                        true,
                    );
                } else if self.editing_group || hovered || grp_hov {
                    if grp_hov {
                        self.renderer.fill_round_rect(grp_rc, R_INNER, p.accent);
                    } else {
                        self.renderer
                            .fill_round_rect(grp_rc, R_INNER, rgba(20, 14, 22, 0.78));
                    }
                    self.renderer.draw_text(
                        s.btn_group_pick,
                        grp_rc,
                        &self.renderer.font_caption,
                        if grp_hov {
                            p.accent_text
                        } else {
                            rgba(254, 248, 243, 0.95)
                        },
                        true,
                        false,
                        true,
                    );
                }
                self.hits.push(HitRegion {
                    rect: grp_rc,
                    action: Action::ToggleVideoInActiveGroup(group_toggle_path.clone()),
                });
            }

            if is_missing {
                let del_rc = rect(
                    cx + card_w - 28.0,
                    cy + 6.0,
                    cx + card_w - 6.0,
                    cy + 28.0,
                );
                if hovered || pt_in_rect(self.mouse_x, self.mouse_y, del_rc) {
                    self.renderer
                        .fill_round_rect(del_rc, R_INNER, rgba(20, 14, 22, 0.78));
                    self.draw_icon_button(
                        del_rc,
                        "\u{E711}",
                        true,
                        Action::RemoveLibraryVideo(disp_path.clone()),
                    );
                }
            } else if hovered {
                let top = if has_active_group { inner.bottom - 35.0 } else { cy + SP_2 };
                let more_rc = rect(crc.right - 36.0, top, crc.right - SP_2, top + 28.0);
                let more_hov = pt_in_rect(self.mouse_x, self.mouse_y, more_rc);
                self.renderer.fill_round_rect(
                    more_rc, R_CTRL, rgba(12, 18, 26, if more_hov { 0.94 } else { 0.72 }),
                );
                self.renderer.draw_text(
                    "\u{E712}",
                    more_rc,
                    &self.renderer.font_icon_sm,
                    if more_hov {
                        rgba(255, 255, 255, 1.0)
                    } else {
                        rgba(248, 250, 252, 0.88)
                    },
                    true,
                    false,
                    true,
                );
                self.hits.push(HitRegion {
                    rect: more_rc,
                    action: Action::OpenCardMenu(path.clone(), more_rc.right, more_rc.bottom + 2.0),
                });
            }

            if is_drag_src {
                self.renderer.fill_round_rect(
                    crc,
                    R_CARD,
                    rgba(10, 14, 24, if p.dark { 0.58 } else { 0.36 }),
                );
                self.renderer
                    .stroke_round_rect(crc, R_CARD, p.accent, 1.5);
            }

            if let Some((src_idx, dst_idx)) = drag_active {
                if dst_idx == i && dst_idx != src_idx {
                    let bar_x = if dst_idx < src_idx {
                        (cx - gap * 0.5 - 2.0).max(x - 2.0)
                    } else {
                        (cx + card_w + gap * 0.5 - 2.0).min(x + w - 2.0)
                    };
                    self.renderer.fill_round_rect_gradient(
                        rect(bar_x, cy + 4.0, bar_x + 4.0, cy + card_h - 4.0),
                        2.0,
                        p.accent_start,
                        p.accent_mid,
                        p.accent_end,
                    );
                }
            }
        }

        self.request_gallery_thumbnails(families, cols);
        let rows = families.len().div_ceil(cols);
        y + rows as f32 * (card_h + gap) + SP_1
    }

    fn resolve_active_video_dims(&mut self) -> Result<(u32, u32), &'static str> {
        let path = &self.config.video_path;
        if let Some(primary) = self.telemetry.as_ref().and_then(|t| t.primary.as_ref()) {
            if primary.video_path.eq_ignore_ascii_case(path) && primary.video_w >= 2 && primary.video_h >= 2 {
                return Ok((primary.video_w, primary.video_h));
            }
        }
        let s = tr(self.lang);
        if self.missing_paths.contains(path) {
            return Err(s.toast_missing_file);
        }
        let info = self.media.request(path).ok_or(s.loading_file_info)?.info;
        if info.width < 2 || info.height < 2 {
            return Err(s.no_video_dimensions);
        }
        Ok((info.width, info.height))
    }

    pub(super) fn push_cover_offset_live(&mut self, force: bool) {
        let now = std::time::Instant::now();
        let should_push = force
            || self
                .cover.last_push
                .is_none_or(|t| now.duration_since(t) >= std::time::Duration::from_millis(65));
        if !should_push {
            // A short wheel burst may end before the next live-preview update.
            unsafe { let _ = SetTimer(self.hwnd, TIMER_COVER_SAVE, 70, None); }
            return;
        }
        unsafe { let _ = KillTimer(self.hwnd, TIMER_COVER_SAVE); }
        if self.config.active_cover_offset_x() == self.last_saved_config.active_cover_offset_x()
            && self.config.active_cover_offset_y() == self.last_saved_config.active_cover_offset_y()
        {
            return;
        }
        self.cover.last_push = Some(now);
        if !self.save_ui_config() {
            self.cover.input_focused = false;
            self.cover.input_buf.clear();
            if std::mem::take(&mut self.cover.dragging) {
                unsafe { let _ = ReleaseCapture(); }
            }
            return;
        }
        self.send_ipc_async_and_refresh("RELOAD", false);
    }

    pub(super) fn cover_is_vertical(&self) -> bool {
        self.cover.preview.is_some_and(|cp| cp.has_vert_crop)
    }

    pub(super) fn active_cover_offset(&self) -> u8 {
        if self.cover_is_vertical() {
            self.config.active_cover_offset_y()
        } else {
            self.config.active_cover_offset_x()
        }
    }

    pub(super) fn set_active_cover_offset(&mut self, val: u8) {
        let active_path = self.config.video_path.clone();
        if active_path.is_empty() {
            return;
        }
        if self.cover_is_vertical() {
            self.config.set_cover_offset_y_for(&active_path, val);
        } else {
            self.config.set_cover_offset_for(&active_path, val);
        }
    }

    pub(super) fn focus_cover_input(&mut self) {
        if !self.cover.input_focused {
            self.cover.initial_offset = self.active_cover_offset();
        }
        self.cover.input_focused = true;
        self.cover.input_buf = self.active_cover_offset().to_string();
        self.cover.input_replace_on_type = true;
        self.overlays.active_info = None;
        self.request_repaint();
    }

    pub(super) fn commit_cover_input(&mut self) {
        if !self.cover.input_focused {
            return;
        }
        self.cover.input_focused = false;
        self.cover.input_replace_on_type = false;
        let cur = self.active_cover_offset();
        let next = parse_cover_coord_input(&self.cover.input_buf, cur);
        self.cover.input_buf.clear();
        if !self.config.video_path.is_empty() && next != cur {
            self.set_active_cover_offset(next);
        }
        self.push_cover_offset_live(true);
        self.request_repaint();
    }

    pub(super) fn cancel_cover_input(&mut self) {
        if self.cover.input_focused || self.cover.dragging {
            self.cover.dragging = false;
            self.cover.input_focused = false;
            self.cover.input_replace_on_type = false;
            self.cover.input_buf.clear();
            self.set_active_cover_offset(self.cover.initial_offset);
            self.push_cover_offset_live(true);
            self.request_repaint();
        }
    }

    pub(super) fn nudge_cover_offset(&mut self, delta: i32) {
        if self.config.video_path.is_empty() {
            return;
        }
        let cur = self.active_cover_offset() as i32;
        let next = (cur + delta).clamp(0, 100) as u8;
        if next as i32 != cur {
            self.set_active_cover_offset(next);
            if self.cover.input_focused {
                self.cover.input_buf = next.to_string();
                self.cover.input_replace_on_type = false;
            }
            self.push_cover_offset_live(false);
            self.request_repaint();
        }
    }

    /// Minimalist, elegant Cover framing panel shown inline beneath "Scaling Mode -> Crop to Fill":
    /// Left: clean numeric coordinate input (`X [ 50 ] %`) with optional `↺ 50` center reset.
    /// Right: real-aspect-ratio visual preview of the active wallpaper with darkened cropped wings
    /// and a draggable viewfinder frame illustrating the exact portion shown on the primary monitor.
    pub(super) fn draw_cover_framing_row(&mut self, x: f32, y: f32, w: f32, row_h: f32) {
        let p = self.palette;
        let s = tr(self.lang);
        let offset_x = self.config.active_cover_offset_x();
        let offset_y = self.config.active_cover_offset_y();

        let preview_slot_w = (w * 0.36).clamp(168.0, 218.0);
        let preview_slot_h = (row_h - 16.0).max(62.0);
        let preview_slot_r = x + w - SP_4;
        let preview_slot_l = preview_slot_r - preview_slot_w;
        let preview_slot_t = y + (row_h - preview_slot_h) * 0.5;

        // Compute real video vs primary monitor aspect ratios first so prefix (`X` vs `Y`) matches!
        let (vw, vh) = match self.resolve_active_video_dims() {
            Ok(dims) => dims,
            Err(message) => {
                self.renderer.draw_text(
                    message, rect(x + SP_4, y, x + w - SP_4, y + row_h),
                    &self.renderer.font_tooltip, p.text_secondary, false, false, true,
                );
                return;
            }
        };
        let (mw, mh) = self
            .telemetry
            .as_ref()
            .and_then(|t| t.primary.as_ref())
            .filter(|m| m.width > 1 && m.height > 1)
            .map(|m| (m.width as u32, m.height as u32))
            .or_else(|| {
                crate::desktop::primary_monitor()
                    .map(|m| (m.width().max(2) as u32, m.height().max(2) as u32))
            })
            .unwrap_or((1920, 1080));

        let vid_ar = (vw as f32 / vh as f32).clamp(0.45, 3.2);
        let mon_ar = (mw as f32 / mh as f32).clamp(0.5, 3.6);
        let slot_rc = rect(
            preview_slot_l,
            preview_slot_t,
            preview_slot_r,
            preview_slot_t + preview_slot_h,
        );
        let (vid_rc, crop_rc, has_horiz_crop, has_vert_crop) =
            compute_cover_preview_rects(slot_rc, vid_ar, mon_ar, offset_x, offset_y);
        let active_offset = if has_vert_crop { offset_y } else { offset_x };

        let left_l = x + SP_4;
        let left_r = (preview_slot_l - 14.0).max(left_l + 160.0);

        // Row 1 (left): crisp title + info icon
        let lbl_w = (estimate_text_width_dip(s.lbl_cover_pos) * 1.12).min(left_r - left_l - 28.0);
        self.renderer.draw_text(
            s.lbl_cover_pos,
            rect(left_l, y + 9.0, left_l + lbl_w + 6.0, y + 29.0),
            &self.renderer.font_body_semi,
            p.text_primary,
            false,
            false,
            true,
        );
        self.draw_info_button(left_l + lbl_w + 16.0, y + 19.0, s.sub_cover_pos);

        // Row 2 (left): sleek numeric coordinate input (`X  [ 50 ]  %`) + optional `↺ 50` reset pill
        let input_rc = rect(left_l, y + 34.0, left_l + 114.0, y + 60.0);
        let input_hov = self.overlays.card_menu.is_none() && pt_in_rect(self.mouse_x, self.mouse_y, input_rc);
        if self.cover.input_focused {
            self.renderer.fill_round_rect(
                rect(
                    input_rc.left - 1.5,
                    input_rc.top - 1.5,
                    input_rc.right + 1.5,
                    input_rc.bottom + 1.5,
                ),
                7.5,
                D2D1_COLOR_F {
                    a: if p.dark { 0.22 } else { 0.16 },
                    ..p.accent
                },
            );
        }
        self.renderer.fill_round_rect(
            input_rc,
            6.5,
            if self.cover.input_focused {
                p.card_bg
            } else if input_hov {
                p.nav_hover
            } else {
                p.control_bg
            },
        );
        self.renderer.stroke_round_rect(
            input_rc,
            6.5,
            if self.cover.input_focused {
                p.accent
            } else if input_hov {
                p.text_secondary
            } else {
                p.control_border
            },
            if self.cover.input_focused { 1.5 } else { 0.9 },
        );

        // Prefix `X` (wide crop) or `Y` (portrait/tall vertical crop)
        self.renderer.draw_text(
            if has_vert_crop { "Y" } else { "X" },
            rect(input_rc.left + 8.0, input_rc.top, input_rc.left + 24.0, input_rc.bottom),
            &self.renderer.font_caption,
            p.text_secondary,
            true,
            false,
            true,
        );
        // Vertical hairline separator after `X`
        self.renderer.fill_round_rect(
            rect(input_rc.left + 25.0, input_rc.top + 6.0, input_rc.left + 26.0, input_rc.bottom - 6.0),
            0.5,
            p.control_border,
        );

        // Editable coordinate text (`0`..`100`)
        let val_rc = rect(input_rc.left + 28.0, input_rc.top + 2.0, input_rc.right - 26.0, input_rc.bottom - 2.0);
        let display_val = if self.cover.input_focused {
            if self.cover.input_replace_on_type {
                self.cover.input_buf.clone()
            } else {
                format!("{}|", self.cover.input_buf)
            }
        } else {
            active_offset.to_string()
        };
        if self.cover.input_focused && self.cover.input_replace_on_type {
            self.renderer.fill_round_rect(
                rect(val_rc.left + 6.0, val_rc.top + 2.0, val_rc.right - 6.0, val_rc.bottom - 2.0),
                3.5,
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
            if self.cover.input_focused { p.accent } else { p.text_primary },
            true,
            false,
            true,
        );

        // Suffix `%`
        self.renderer.draw_text(
            "%",
            rect(input_rc.right - 24.0, input_rc.top, input_rc.right - 6.0, input_rc.bottom),
            &self.renderer.font_caption,
            p.text_secondary,
            true,
            false,
            true,
        );
        self.cover.input_rect = Some(input_rc);

        // Range hint `0–100` or one-click `↺ 50` center reset pill
        if active_offset != 50 {
            let rst_rc = rect(input_rc.right + 8.0, input_rc.top, input_rc.right + 56.0, input_rc.bottom);
            let rst_hov = self.overlays.card_menu.is_none() && pt_in_rect(self.mouse_x, self.mouse_y, rst_rc);
            self.renderer.fill_round_rect(
                rst_rc,
                6.0,
                if rst_hov { p.nav_hover } else { p.control_bg },
            );
            self.renderer
                .stroke_round_rect(rst_rc, 6.0, p.control_border, 0.8);
            self.renderer.draw_text(
                "↺ 50",
                rst_rc,
                &self.renderer.font_caption,
                if rst_hov { p.accent } else { p.text_secondary },
                true,
                false,
                true,
            );
            self.hits.push(HitRegion {
                rect: rst_rc,
                action: if has_vert_crop {
                    Action::SetCoverOffsetY(50)
                } else {
                    Action::SetCoverOffsetX(50)
                },
            });
        } else {
            self.renderer.draw_text(
                "0 – 100",
                rect(input_rc.right + 10.0, input_rc.top, left_r, input_rc.bottom),
                &self.renderer.font_caption,
                p.text_secondary,
                false,
                false,
                true,
            );
        }

        // Row 3 (left): concise resolution / crop status caption
        let hint_text = if has_horiz_crop {
            let crop_pct = ((1.0 - (mon_ar / vid_ar)).max(0.0) * 100.0).round() as u32;
            format!("{}×{} → {}×{}  ·  ±{}%", vw, vh, mw, mh, crop_pct)
        } else if has_vert_crop {
            let crop_pct = ((1.0 - (vid_ar / mon_ar)).max(0.0) * 100.0).round() as u32;
            format!("{}×{} → {}×{}  ·  ↕±{}%", vw, vh, mw, mh, crop_pct)
        } else {
            s.cover_pos_no_crop_hint.to_string()
        };
        self.renderer.draw_text(
            &hint_text,
            rect(left_l, y + 64.0, left_r, y + row_h - 4.0),
            &self.renderer.font_caption,
            p.text_secondary,
            false,
            false,
            true,
        );

        // Right column: refined visual viewfinder box
        self.renderer
            .fill_round_rect(slot_rc, 6.5, rgba(8, 13, 24, if p.dark { 0.50 } else { 0.08 }));
        self.renderer
            .stroke_round_rect(slot_rc, 6.5, p.control_border, 0.8);

        self.renderer
            .fill_round_rect(vid_rc, 5.0, rgba(16, 24, 40, 0.92));
        if !self.config.video_path.is_empty() {
            let _ = self.renderer.draw_thumbnail_rounded(
                &self.config.video_path,
                vid_rc,
                5.0,
                false,
                false,
            );
        }

        // Darken excluded regions outside the viewfinder box
        let scrim = rgba(4, 8, 18, 0.65);
        if crop_rc.left > vid_rc.left + 0.5 {
            self.renderer.fill_round_rect(
                rect(vid_rc.left, vid_rc.top, crop_rc.left, vid_rc.bottom),
                2.0,
                scrim,
            );
        }
        if crop_rc.right < vid_rc.right - 0.5 {
            self.renderer.fill_round_rect(
                rect(crop_rc.right, vid_rc.top, vid_rc.right, vid_rc.bottom),
                2.0,
                scrim,
            );
        }
        if crop_rc.top > vid_rc.top + 0.5 {
            self.renderer.fill_round_rect(
                rect(vid_rc.left, vid_rc.top, vid_rc.right, crop_rc.top),
                2.0,
                scrim,
            );
        }
        if crop_rc.bottom < vid_rc.bottom - 0.5 {
            self.renderer.fill_round_rect(
                rect(vid_rc.left, crop_rc.bottom, vid_rc.right, vid_rc.bottom),
                2.0,
                scrim,
            );
        }

        self.renderer
            .stroke_round_rect(vid_rc, 5.0, rgba(255, 255, 255, 0.22), 0.9);

        let box_hov = self.cover.dragging
            || (self.overlays.card_menu.is_none() && pt_in_rect(self.mouse_x, self.mouse_y, vid_rc));
        self.renderer.stroke_round_rect(
            crop_rc,
            4.0,
            if box_hov { p.accent_hover_start } else { p.accent },
            if box_hov { 2.2 } else { 1.8 },
        );
        self.renderer.stroke_round_rect(
            rect(
                crop_rc.left + 1.5,
                crop_rc.top + 1.5,
                crop_rc.right - 1.5,
                crop_rc.bottom - 1.5,
            ),
            3.0,
            rgba(255, 255, 255, 0.72),
            0.85,
        );

        let brk = 7.0f32.min((crop_rc.right - crop_rc.left) * 0.24);
        let brk_c = rgba(255, 255, 255, 0.94);
        self.renderer.fill_round_rect(
            rect(crop_rc.left + 3.0, crop_rc.top + 3.0, crop_rc.left + 3.0 + brk, crop_rc.top + 4.8),
            0.9,
            brk_c,
        );
        self.renderer.fill_round_rect(
            rect(crop_rc.right - 3.0 - brk, crop_rc.top + 3.0, crop_rc.right - 3.0, crop_rc.top + 4.8),
            0.9,
            brk_c,
        );
        self.renderer.fill_round_rect(
            rect(crop_rc.left + 3.0, crop_rc.bottom - 4.8, crop_rc.left + 3.0 + brk, crop_rc.bottom - 3.0),
            0.9,
            brk_c,
        );
        self.renderer.fill_round_rect(
            rect(crop_rc.right - 3.0 - brk, crop_rc.bottom - 4.8, crop_rc.right - 3.0, crop_rc.bottom - 3.0),
            0.9,
            brk_c,
        );

        let mid_x = (crop_rc.left + crop_rc.right) * 0.5;
        let mid_y = (crop_rc.top + crop_rc.bottom) * 0.5;
        let pill_rc = rect(mid_x - 14.0, mid_y - 8.0, mid_x + 14.0, mid_y + 8.0);
        self.renderer
            .fill_round_rect(pill_rc, 4.0, rgba(8, 16, 30, 0.74));
        self.renderer.draw_text(
            if has_horiz_crop {
                "↔"
            } else if has_vert_crop {
                "↕"
            } else {
                "□"
            },
            pill_rc,
            &self.renderer.font_caption,
            rgba(255, 255, 255, 0.95),
            true,
            false,
            true,
        );

        self.cover.preview = Some(CoverPreviewGeom {
            vid_rect: vid_rc,
            crop_rect: crop_rc,
            has_horiz_crop,
            has_vert_crop,
        });
    }

}
