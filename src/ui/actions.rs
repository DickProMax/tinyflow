use super::*;

impl SettingsApp {
    pub(super) fn open_card_context_menu(&mut self, path: String, anchor_x: f32, anchor_y: f32) {
        use crate::player::transcode::{
            classify_copy_variant, existing_copy_for_preset, fold_library_families,
            lower_compression_presets, probe_video_dimensions, CopyVariantKind,
        };
        let s = tr(self.lang);
        let mut items = Vec::new();
        let mut variant_paths: Vec<String> = Vec::new();

        let active_video = self.active_video_for_selected().to_string();
        let families = fold_library_families(&self.config.library, &active_video);
        let family = families
            .into_iter()
            .find(|f| f.contains_path(&path));

        let (source_opt, family_members, mut cleanable_copies, surviving_fallback) =
            if let Some(ref fam) = family {
                let fallback = fam
                    .source_path
                    .clone()
                    .or_else(|| fam.members.first().map(|(_, p)| p.clone()));
                (
                    fam.source_path.clone(),
                    fam.member_paths(),
                    fam.cleanable_derived_copies(),
                    fallback,
                )
            } else {
                let kind = classify_copy_variant(Path::new(&path));
                let src = if kind == CopyVariantKind::Source {
                    Some(path.clone())
                } else {
                    None
                };
                (src, vec![path.clone()], Vec::new(), Some(path.clone()))
            };

        let push_variant_switch =
            |items: &mut Vec<CardMenuItem>,
             variant_paths: &mut Vec<String>,
             label: String,
             target_path: String| {
                let is_cur =
                    !active_video.is_empty() && active_video.eq_ignore_ascii_case(&target_path);
                let idx = variant_paths.len();
                variant_paths.push(target_path);
                items.push(CardMenuItem {
                    label: if is_cur {
                        format!("✓ {}", label)
                    } else {
                        format!("{}{}", s.ctx_switch_prefix, label)
                    },
                    cmd: if is_cur {
                        None
                    } else {
                        Some(CardMenuCmd::ApplyVariant(idx))
                    },
                    disabled: is_cur,
                    danger: false,
                });
            };

        let mut added_variant_section = false;
        // 1. Original source option (if source exists in this family)
        if let Some(ref src_path) = source_opt {
            let meta = self.get_copy_hover_meta(src_path);
            push_variant_switch(
                &mut items,
                &mut variant_paths,
                format!("{} ({})", s.ctx_variant_source, meta),
                src_path.clone(),
            );
            added_variant_section = true;

            // 2. Derived performance presets: instant switch if copy already exists (in library or on disk),
            // or one-click Media Foundation transcode if not yet generated.
            let mut presets_to_check: Vec<(ImportResolution, &str, &str)> = Vec::new();
            let stem_lower = Path::new(src_path)
                .file_stem()
                .and_then(|st| st.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if !stem_lower.ends_with("_orig") {
                presets_to_check.push((
                    ImportResolution::Original,
                    s.ctx_remaster_orig,
                    s.ctx_variant_orig,
                ));
            }
            let (w, h) = probe_video_dimensions(src_path).unwrap_or((0, 0));
            for preset in lower_compression_presets(w, h) {
                match preset {
                    ImportResolution::P1440 => presets_to_check.push((preset, s.ctx_compress_2k, "2K")),
                    ImportResolution::P1080 => presets_to_check.push((preset, s.ctx_compress_1080, "1080p")),
                    ImportResolution::P720 => presets_to_check.push((preset, s.ctx_compress_720, "720p")),
                    ImportResolution::Original => {}
                }
            }
            for (preset, gen_lbl, switch_tag) in presets_to_check {
                let existing = family
                    .as_ref()
                    .and_then(|fam| {
                        let want = match preset {
                            ImportResolution::Original => CopyVariantKind::OrigLowVram,
                            ImportResolution::P1440 => CopyVariantKind::P1440,
                            ImportResolution::P1080 => CopyVariantKind::P1080,
                            ImportResolution::P720 => CopyVariantKind::P720,
                        };
                        fam.members
                            .iter()
                            .find(|(k, _)| *k == want)
                            .map(|(_, p)| p.clone())
                    })
                    .or_else(|| {
                        existing_copy_for_preset(Path::new(src_path), preset)
                            .map(|p| p.to_string_lossy().to_string())
                    });
                if let Some(copy_path) = existing {
                    if !cleanable_copies
                        .iter()
                        .any(|c| c.eq_ignore_ascii_case(&copy_path))
                    {
                        cleanable_copies.push(copy_path.clone());
                    }
                    let meta = self.get_copy_hover_meta(&copy_path);
                    push_variant_switch(
                        &mut items,
                        &mut variant_paths,
                        format!("{} ({})", switch_tag, meta),
                        copy_path,
                    );
                } else {
                    items.push(CardMenuItem {
                        label: gen_lbl.to_string(),
                        cmd: Some(CardMenuCmd::Compress(preset)),
                        disabled: false,
                        danger: false,
                    });
                }
            }
        } else if let Some(ref fam) = family {
            // Only derived copies exist (source removed): still allow instant switching between them!
            for (kind, mpath) in &fam.members {
                let tag = match kind {
                    CopyVariantKind::OrigLowVram => s.ctx_variant_orig,
                    _ => kind.short_tag(),
                };
                let meta = self.get_copy_hover_meta(mpath);
                push_variant_switch(
                    &mut items,
                    &mut variant_paths,
                    format!("{} ({})", tag, meta),
                    mpath.clone(),
                );
                added_variant_section = true;
            }
        }

        if added_variant_section {
            items.push(CardMenuItem {
                label: String::new(),
                cmd: None,
                disabled: true,
                danger: false,
            });
        }

        let target_apply_path = family
            .as_ref()
            .map(|f| f.active_path.clone())
            .unwrap_or_else(|| path.clone());
        let menu_primary_path = source_opt.unwrap_or_else(|| target_apply_path.clone());

        items.push(CardMenuItem {
            label: s.ctx_apply_wall.to_string(),
            cmd: Some(CardMenuCmd::Apply),
            disabled: false,
            danger: false,
        });
        items.push(CardMenuItem {
            label: s.ctx_reveal_file.to_string(),
            cmd: Some(CardMenuCmd::Reveal),
            disabled: false,
            danger: false,
        });
        items.push(CardMenuItem {
            label: String::new(),
            cmd: None,
            disabled: true,
            danger: false,
        });
        if !cleanable_copies.is_empty() {
            items.push(CardMenuItem {
                label: format!("{} ({})", s.ctx_clean_derived, cleanable_copies.len()),
                cmd: Some(CardMenuCmd::CleanDerivedCopies),
                disabled: false,
                danger: true,
            });
        }
        items.push(CardMenuItem {
            label: s.ctx_remove_wall.to_string(),
            cmd: Some(CardMenuCmd::RemoveFromLibrary),
            disabled: false,
            danger: false,
        });
        items.push(CardMenuItem {
            label: s.ctx_delete_file.to_string(),
            cmd: Some(CardMenuCmd::DeleteFile),
            disabled: false,
            danger: true,
        });

        self.overlays.active_info = None;
        self.overlays.card_menu = Some(CardContextMenu {
            path: menu_primary_path,
            apply_path: target_apply_path,
            variant_paths,
            family_members,
            cleanable_copies,
            surviving_fallback,
            anchor_x,
            anchor_y,
            rect: rect(0.0, 0.0, 0.0, 0.0),
            items,
            confirm_cmd: None,
        });
        self.request_repaint();
    }

    pub(super) fn open_group_context_menu(&mut self, anchor_x: f32, anchor_y: f32) {
        let s = tr(self.lang);
        let items = vec![
            CardMenuItem {
                label: s.menu_clear_group.to_string(),
                cmd: Some(CardMenuCmd::ClearGroup),
                disabled: false,
                danger: false,
            },
            CardMenuItem {
                label: s.menu_delete_group.to_string(),
                cmd: Some(CardMenuCmd::DeleteGroup),
                disabled: false,
                danger: true,
            },
        ];
        self.overlays.active_info = None;
        self.overlays.card_menu = Some(CardContextMenu {
            path: String::new(),
            apply_path: String::new(),
            variant_paths: Vec::new(),
            family_members: Vec::new(),
            cleanable_copies: Vec::new(),
            surviving_fallback: None,
            anchor_x,
            anchor_y,
            rect: rect(0.0, 0.0, 0.0, 0.0),
            items,
            confirm_cmd: None,
        });
        self.request_repaint();
    }

    pub(super) fn handle_card_menu_cmd(&mut self, cmd: CardMenuCmd) {
        if matches!(
            cmd,
            CardMenuCmd::DeleteFile | CardMenuCmd::DeleteGroup | CardMenuCmd::CleanDerivedCopies
        ) {
            let confirmed = self
                .overlays.card_menu
                .as_ref()
                .is_some_and(|m| m.confirm_cmd == Some(cmd));
            if !confirmed {
                if let Some(m) = self.overlays.card_menu.as_mut() {
                    m.confirm_cmd = Some(cmd);
                }
                self.request_repaint();
                return;
            }
        }

        let Some(menu) = self.overlays.card_menu.take() else {
            return;
        };
        let path = menu.path;
        let s = tr(self.lang);

        match cmd {
            CardMenuCmd::Compress(preset) => {
                self.start_mp4_convert_batch(vec![path], preset, true, false);
            }
            CardMenuCmd::ApplyVariant(idx) => {
                if let Some(target) = menu.variant_paths.get(idx).cloned() {
                    self.config.add_to_library(&target);
                    self.thumbs.request(&target);
                    self.apply_video_to_target(target);
                }
            }
            CardMenuCmd::Apply => {
                let target = if menu.apply_path.is_empty() {
                    path
                } else {
                    menu.apply_path
                };
                self.apply_video_to_target(target);
            }
            CardMenuCmd::Reveal => {
                let _ = std::process::Command::new("explorer.exe")
                    .arg(format!("/select,{}", path))
                    .spawn();
                self.request_repaint();
            }
            CardMenuCmd::CleanDerivedCopies => {
                self.clean_derived_copies_async(menu.cleanable_copies, menu.surviving_fallback);
            }
            CardMenuCmd::RemoveFromLibrary => {
                let members = if menu.family_members.is_empty() {
                    vec![path]
                } else {
                    menu.family_members
                };
                for m in &members {
                    self.config.remove_from_library(m);
                    self.copy_meta.remove(&m.to_ascii_lowercase());
                    self.missing_paths.retain(|x| !x.eq_ignore_ascii_case(m));
                }
                self.renderer
                    .prune_thumbnails(&self.config.library, BRAND_ICON_KEY);
                self.thumbs.prune(&self.config.library);
                self.save_and_reload(s.toast_saved);
            }
            CardMenuCmd::DeleteFile => {
                self.delete_wallpaper_file_async(path);
            }
            CardMenuCmd::ClearGroup => {
                let _ = self.execute_action(Action::ClearActiveGroup);
            }
            CardMenuCmd::DeleteGroup => {
                let _ = self.execute_action(Action::DeleteActiveGroup);
            }
        }
    }

    /// Moves all cleanable derived copies of a wallpaper family to the Windows Recycle Bin while
    /// preserving the surviving playable source/variant (automatically switching playback if needed).
    pub(super) fn clean_derived_copies_async(
        &mut self,
        copies: Vec<String>,
        surviving_fallback: Option<String>,
    ) {
        if copies.is_empty() {
            return;
        }
        let s = tr(self.lang);
        let preserved_offset = surviving_fallback
            .as_deref()
            .map(|surv| self.config.cover_offset_for(surv))
            .unwrap_or(50);
        let active_was_cleaned = copies
            .iter()
            .any(|c| self.config.video_path.eq_ignore_ascii_case(c));
        for c in &copies {
            self.config.remove_from_library(c);
            self.copy_meta.remove(&c.to_ascii_lowercase());
            self.missing_paths.retain(|x| !x.eq_ignore_ascii_case(c));
        }
        if let Some(ref surv) = surviving_fallback {
            if preserved_offset != 50 {
                self.config.set_cover_offset_for(surv, preserved_offset);
            }
        }
        if active_was_cleaned {
            self.config.video_path = surviving_fallback
                .or_else(|| self.config.library.first().cloned())
                .unwrap_or_default();
        }
        self.save_ui_config();
        self.renderer
            .prune_thumbnails(&self.config.library, BRAND_ICON_KEY);
        self.thumbs.prune(&self.config.library);
        self.overlays.toast = Some(s.toast_cleaned_derived.to_string());
        self.request_repaint();

        let (tx, rx) = mpsc::channel();
        self.jobs.delete_rx = Some(rx);
        let hwnd_raw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let _ = ipc::send_command("RELOAD");
            let mut all_ok = true;
            let mut last_err = String::new();
            for copy_path in copies {
                if !Path::new(&copy_path).exists() {
                    continue;
                }
                let mut ok = false;
                for attempt in 0..6 {
                    if attempt > 0 {
                        std::thread::sleep(std::time::Duration::from_millis(120));
                    }
                    match move_file_to_recycle_bin(&copy_path) {
                        Ok(()) => {
                            ok = true;
                            break;
                        }
                        Err(e) => last_err = e,
                    }
                }
                if !ok {
                    all_ok = false;
                }
            }
            let _ = tx.send(if all_ok {
                Ok(String::new())
            } else {
                Err(last_err)
            });
            unsafe {
                let _ = PostMessageW(
                    HWND(hwnd_raw as *mut _),
                    WM_DELETE_DONE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }

    pub(super) fn delete_wallpaper_file_async(&mut self, path: String) {
        // Detach from library, groups, and active playback immediately so the daemon releases
        // its Media Foundation file lock before we move the file to the Windows Recycle Bin.
        self.config.remove_from_library(&path);
        self.copy_meta.remove(&path.to_ascii_lowercase());
        self.missing_paths.retain(|m| !m.eq_ignore_ascii_case(&path));
        if self
            .overlays.oversize_prompt
            .as_ref()
            .is_some_and(|pr| pr.path.eq_ignore_ascii_case(&path))
        {
            self.overlays.oversize_prompt = None;
        }
        let fallback = self.config.library.first().cloned().unwrap_or_default();
        if self.config.video_path.eq_ignore_ascii_case(&path) {
            self.config.video_path = fallback;
        }
        self.save_ui_config();
        self.renderer
            .prune_thumbnails(&self.config.library, BRAND_ICON_KEY);
        self.thumbs.prune(&self.config.library);
        self.request_repaint();

        let (tx, rx) = mpsc::channel();
        self.jobs.delete_rx = Some(rx);
        let hwnd_raw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            // Ask daemon to reload first so it drops any open handle on `path`.
            let _ = ipc::send_command("RELOAD");
            let mut last_err = String::new();
            let mut ok = false;
            for attempt in 0..6 {
                if attempt > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(120));
                }
                match move_file_to_recycle_bin(&path) {
                    Ok(()) => {
                        ok = true;
                        break;
                    }
                    Err(e) => {
                        last_err = e;
                    }
                }
            }
            let _ = tx.send(if ok { Ok(path) } else { Err(last_err) });
            unsafe {
                let _ = PostMessageW(
                    HWND(hwnd_raw as *mut _),
                    WM_DELETE_DONE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }

    pub(super) fn save_ui_config(&mut self) {
        let _ = self.config.save_diff_from(&mut self.last_saved_config);
    }

    pub(super) fn save_and_reload(&mut self, toast_msg: &str) {
        self.save_ui_config();
        self.overlays.toast = Some(if self.telemetry.is_some() {
            toast_msg.to_string()
        } else {
            tr(self.lang).toast_saved_offline.to_string()
        });
        self.send_ipc_async_and_refresh("RELOAD", false);
        self.request_repaint();
    }

    /// Launches the background `tinyflow.exe` wallpaper daemon asynchronously so the UI thread
    /// never blocks or sleeps waiting for startup.
    pub(super) fn ensure_daemon_running(&mut self) -> bool {
        self.send_ipc_async_and_refresh("RELOAD", true);
        true
    }

    pub(super) fn apply_language(&mut self, setting: LanguageSetting) {
        self.config.language = setting;
        let resolved = setting.resolve();
        if resolved != self.lang {
            self.lang = resolved;
            self.renderer.set_language(resolved);
        }
        let msg = tr(self.lang).toast_saved;
        self.save_and_reload(msg);
    }

    pub(super) fn import_paths(&mut self, paths: Vec<String>) {
        let mut ready_mp4s = Vec::new();
        let mut to_convert = Vec::new();
        for p in paths {
            if !is_supported_video_file(Path::new(&p)) {
                continue;
            }
            if crate::player::transcode::needs_mp4_conversion(&p) {
                to_convert.push(p);
            } else {
                self.missing_paths.retain(|m| !m.eq_ignore_ascii_case(&p));
                self.config.add_to_library(&p);
                self.thumbs.request(&p);
                ready_mp4s.push(p);
            }
        }
        self.renderer
            .prune_thumbnails(&self.config.library, BRAND_ICON_KEY);
        self.thumbs.prune(&self.config.library);
        if ready_mp4s.is_empty() && to_convert.is_empty() {
            self.overlays.toast = Some(tr(self.lang).toast_unsupported.to_string());
            self.request_repaint();
            return;
        }

        let in_group_edit = self.editing_group && !self.config.active_group.is_empty();
        if !ready_mp4s.is_empty() {
            // Only prompt to create a compressed copy when the loaded MP4 is oversized enough to
            // risk high GPU/RAM usage and compressing at the target cap (default 2K) gives a real benefit.
            let check_preset = if self.config.import_resolution == ImportResolution::Original {
                ImportResolution::P1440
            } else {
                self.config.import_resolution
            };
            let prompt_candidate = ready_mp4s.iter().find_map(|p| {
                if crate::player::transcode::existing_copy_for_preset(Path::new(p), check_preset)
                    .is_some()
                {
                    return None;
                }
                crate::player::transcode::inspect_mp4_oversize(p, check_preset)
                    .map(|info| OversizePrompt {
                        path: p.clone(),
                        info,
                    })
            });
            if in_group_edit {
                let msg = tr(self.lang).toast_saved;
                self.save_and_reload(msg);
            } else if let Some(first) = ready_mp4s.first().cloned() {
                self.apply_video_to_target(first);
            }
            self.overlays.oversize_prompt = prompt_candidate;
            self.request_repaint();
        }

        if !to_convert.is_empty() {
            // Any imported non-MP4 format always converts at Original resolution by default
            // (and does NOT count as a compressed copy).
            let apply_first = ready_mp4s.is_empty() && !in_group_edit;
            self.start_mp4_convert_batch(
                to_convert,
                ImportResolution::Original,
                apply_first,
                true,
            );
        }
    }

    pub(super) fn refresh_missing_paths(&mut self) {
        self.missing_paths.clear();
        for p in &self.config.library {
            if !Path::new(p).exists() {
                self.missing_paths.insert(p.clone());
            }
        }
    }

    pub(super) fn apply_video_to_target(&mut self, path: String) {
        if !Path::new(&path).exists() {
            self.missing_paths.insert(path);
            self.overlays.toast = Some(tr(self.lang).toast_missing_file.to_string());
            self.request_repaint();
            return;
        }
        // Keep the live playback engine strictly MP4-focused: convert any legacy non-MP4 entry
        // at Original resolution first.
        if !is_mp4_file(Path::new(&path)) {
            self.start_mp4_convert_batch(vec![path], ImportResolution::Original, true, true);
            return;
        }
        if self
            .overlays.oversize_prompt
            .as_ref()
            .is_some_and(|pr| !pr.path.eq_ignore_ascii_case(&path))
        {
            self.overlays.oversize_prompt = None;
        }
        self.missing_paths.remove(&path);
        self.config.add_to_library(&path);
        self.thumbs.request(&path);
        self.config.manual_paused = false;
        self.config.video_path = path;
        self.save_ui_config();
        if self.telemetry.is_some() {
            self.overlays.toast = Some(tr(self.lang).toast_saved.to_string());
            self.send_ipc_async_and_refresh("RELOAD", false);
        } else {
            self.overlays.toast = Some(tr(self.lang).toast_engine_started.to_string());
            self.send_ipc_async_and_refresh("RELOAD", true);
        }
        self.request_repaint();
    }

    pub(super) fn start_mp4_convert_batch(
        &mut self,
        paths: Vec<String>,
        preset: ImportResolution,
        apply_first: bool,
        was_import: bool,
    ) {
        if paths.is_empty() {
            return;
        }
        if self.jobs.optimizing {
            self.overlays.toast = Some(tr(self.lang).toast_converting_mp4.to_string());
            self.request_repaint();
            return;
        }

        // Strict 1-copy-per-resolution check: reuse existing copies immediately without duplicating!
        let mut reused = Vec::new();
        let mut pending = Vec::new();
        for p in paths {
            if let Some(existing) =
                crate::player::transcode::existing_copy_for_preset(Path::new(&p), preset)
            {
                reused.push(existing);
            } else {
                pending.push(p);
            }
        }
        if !reused.is_empty() {
            let mut first_reused: Option<String> = None;
            for ex in reused {
                let ex_str = ex.to_string_lossy().to_string();
                self.missing_paths
                    .retain(|m| !m.eq_ignore_ascii_case(&ex_str));
                self.config.add_to_library(&ex_str);
                self.thumbs.request(&ex_str);
                if first_reused.is_none() {
                    first_reused = Some(ex_str);
                }
            }
            if pending.is_empty() {
                let msg = tr(self.lang).toast_copy_exists;
                if apply_first {
                    if let Some(first) = first_reused {
                        self.apply_video_to_target(first);
                        self.overlays.toast = Some(msg.to_string());
                        self.request_repaint();
                    }
                } else {
                    self.save_and_reload(msg);
                }
                return;
            }
        }
        let paths = pending;
        let (tx, rx) = mpsc::channel();
        let progress = crate::player::transcode::TranscodeProgress::new(paths.len() as u32);
        let first_name = paths
            .first()
            .and_then(|p| Path::new(p).file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("video")
            .to_string();
        let tag = preset.file_tag().to_ascii_uppercase();
        self.jobs.optimize_rx = Some(rx);
        self.jobs.optimize_progress = Some(Arc::clone(&progress));
        self.jobs.optimize_label = format!("{} → {} MP4", first_name, tag);
        self.jobs.wave_phase = 0.0;
        self.jobs.optimizing = true;
        unsafe {
            let _ = SetTimer(self.hwnd, TIMER_WAVE_ANIM, 50, None);
        }
        let s = tr(self.lang);
        self.overlays.toast = Some(if was_import {
            format!("{} ({})", s.toast_converting_mp4, tag)
        } else {
            format!("{} ({})", s.toast_optimizing, tag)
        });
        self.request_repaint();

        // Apply Cover-mode viewport crop ONLY when the user explicitly opted into
        // `transcode_crop_to_cover` (default false) while Cover scaling is active.
        let cover_monitor = if self.config.transcode_crop_to_cover
            && self.config.scale_mode == ScaleMode::Cover
        {
            self.telemetry
                .as_ref()
                .and_then(|t| t.primary.as_ref())
                .filter(|m| m.width > 1 && m.height > 1)
                .map(|m| (m.width as u32, m.height as u32))
                .or_else(|| {
                    crate::desktop::primary_monitor()
                        .map(|m| (m.width().max(2) as u32, m.height().max(2) as u32))
                })
        } else {
            None
        };
        let bitrate_percent = self.config.transcode_bitrate_percent;
        let jobs: Vec<(String, crate::player::transcode::TranscodeOptions)> = paths
            .into_iter()
            .map(|p| {
                let crop = cover_monitor.map(|(mw, mh)| {
                    crate::player::transcode::TranscodeCropSpec {
                        monitor_w: mw,
                        monitor_h: mh,
                        cover_offset_x: self.config.cover_offset_for(&p),
                        cover_offset_y: self.config.cover_offset_y_for(&p),
                    }
                });
                let opts = crate::player::transcode::TranscodeOptions {
                    crop,
                    bitrate_percent,
                };
                (p, opts)
            })
            .collect();

        let hwnd_raw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let mut converted = Vec::new();
            let mut errors = Vec::new();
            for (idx, (p, opts)) in jobs.iter().enumerate() {
                match crate::player::transcode::transcode_to_mp4_with_options(
                    p,
                    preset,
                    *opts,
                    Some(&progress),
                    idx as u32,
                ) {
                    Ok(out) => converted.push(out),
                    Err(e) => errors.push(e),
                }
            }
            let _ = tx.send(TranscodeJobResult {
                converted,
                errors,
                apply_first,
                was_import,
            });
            unsafe {
                let _ = PostMessageW(
                    HWND(hwnd_raw as *mut _),
                    WM_OPTIMIZE_DONE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }

    pub(super) fn handle_optimize_done(&mut self) {
        self.jobs.optimizing = false;
        self.jobs.optimize_progress = None;
        self.jobs.optimize_label.clear();
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_WAVE_ANIM);
        }
        let Some(rx) = self.jobs.optimize_rx.take() else {
            return;
        };
        if let Ok(job) = rx.try_recv() {
            let mut first_out: Option<String> = None;
            for out_path in job.converted {
                let out_str = out_path.to_string_lossy().to_string();
                self.copy_meta.remove(&out_str.to_ascii_lowercase());
                self.missing_paths
                    .retain(|m| !m.eq_ignore_ascii_case(&out_str));
                self.config.add_to_library(&out_str);
                self.thumbs.request(&out_str);
                if first_out.is_none() {
                    first_out = Some(out_str);
                }
            }
            if let Some(first) = first_out {
                let s = tr(self.lang);
                let ok_msg = if job.was_import {
                    s.toast_converted_ok
                } else {
                    s.toast_optimized_ok
                };
                // If an imported non-MP4 was just converted at Original resolution and is oversized
                // (e.g., 4K > 2K or >= 120 MB), gently prompt whether to also create a 2K copy.
                let prompt_after = if job.was_import {
                    let cap_preset = if self.config.import_resolution == ImportResolution::Original {
                        ImportResolution::P1440
                    } else {
                        self.config.import_resolution
                    };
                    if crate::player::transcode::existing_copy_for_preset(
                        Path::new(&first),
                        cap_preset,
                    )
                    .is_some()
                    {
                        None
                    } else {
                        crate::player::transcode::inspect_mp4_oversize(&first, cap_preset)
                            .map(|info| OversizePrompt {
                                path: first.clone(),
                                info,
                            })
                    }
                } else {
                    None
                };
                if job.apply_first {
                    self.apply_video_to_target(first);
                    self.overlays.oversize_prompt = prompt_after;
                    self.overlays.toast = Some(ok_msg.to_string());
                    self.request_repaint();
                } else {
                    self.overlays.oversize_prompt = prompt_after;
                    self.save_and_reload(ok_msg);
                }
            } else if let Some(err) = job.errors.into_iter().next() {
                self.overlays.toast = Some(err);
                self.request_repaint();
            }
        }
    }

    pub(super) fn get_copy_hover_meta(&mut self, path: &str) -> String {
        let key = path.to_ascii_lowercase();
        if let Some(cached) = self.copy_meta.get(&key) {
            return cached.clone();
        }
        let size_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let (w, h) = crate::player::transcode::probe_video_dimensions(path).unwrap_or((0, 0));
        let formatted = crate::player::transcode::format_copy_meta(w, h, size_bytes);
        self.copy_meta.insert(key, formatted.clone());
        formatted
    }

    pub(super) fn active_video_for_selected(&self) -> &str {
        &self.config.video_path
    }

    pub(super) fn handle_click(&mut self) -> Option<DeferredUiTask> {
        let mx = self.mouse_x;
        let my = self.mouse_y;

        // When the open-source GitHub Star modal is open, clicks are strictly scoped to the modal.
        if self.overlays.star_prompt_open {
            let modal_action = self.hits.iter().rev().find_map(|h| {
                if !pt_in_rect(mx, my, h.rect) {
                    return None;
                }
                match h.action {
                    Action::StarPromptAccept
                    | Action::StarPromptLater
                    | Action::StarPromptDismiss => Some(h.action.clone()),
                    _ => None,
                }
            });
            if let Some(act) = modal_action {
                self.handle_star_modal_action(act);
            } else if self
                .overlays.star_modal_rect
                .is_some_and(|rc| !pt_in_rect(mx, my, rc))
            {
                self.handle_star_modal_action(Action::StarPromptLater);
            }
            return None;
        }

        // When the floating themed card context menu is open, clicks are strictly scoped to it:
        // clicking an enabled item runs it, clicking inside the menu (separator/disabled) keeps it
        // open, and clicking anywhere outside dismisses the menu without activating cards underneath.
        if let Some(menu_rc) = self.overlays.card_menu.as_ref().map(|m| m.rect) {
            let menu_cmd = self.hits.iter().rev().find_map(|h| {
                if !pt_in_rect(mx, my, h.rect) {
                    return None;
                }
                match h.action {
                    Action::CardMenuExec(cmd) => Some(cmd),
                    _ => None,
                }
            });
            if let Some(cmd) = menu_cmd {
                self.handle_card_menu_cmd(cmd);
            } else if !pt_in_rect(mx, my, menu_rc) {
                self.overlays.card_menu = None;
                self.last_hover_idx = None;
                self.request_repaint();
            }
            return None;
        }

        let hit = self
            .hits
            .iter()
            .rev()
            .find(|h| pt_in_rect(mx, my, h.rect))
            .map(|h| h.action.clone());

        let Some(action) = hit else {
            if self.overlays.active_info.is_some() {
                self.overlays.active_info = None;
                self.request_repaint();
            }
            return None;
        };

        if !matches!(action, Action::ToggleInfo(_, _, _)) {
            self.overlays.active_info = None;
        }

        self.execute_action(action)
    }

    pub(super) fn execute_action(&mut self, action: Action) -> Option<DeferredUiTask> {
        let s = tr(self.lang);
        match action {
            Action::SelectTab(tab) => {
                if self.tab != tab {
                    let body_top = H_TITLEBAR;
                    let from_y = self
                        .current_nav_pill_y(body_top)
                        .unwrap_or_else(|| nav_tab_item_y(body_top, self.tab));
                    let to_y = nav_tab_item_y(body_top, tab);
                    self.anims.nav_pill = Some((from_y, to_y, std::time::Instant::now()));
                    self.ensure_ui_anim_timer();
                    self.tab = tab;
                    self.viewport.scroll_y = 0.0;
                    self.overlays.toast = None;
                    if tab == Tab::Power {
                        self.running_apps = enumerate_running_window_apps();
                    }
                    self.request_repaint();
                }
            }
            Action::SetLanguage(setting) => self.apply_language(setting),
            Action::SetUiTheme(style) => {
                self.commit_custom_color_input();
                self.config.ui_theme = style;
                self.apply_theme_live();
                self.save_and_reload(s.toast_saved);
            }
            Action::SetCustomThemePreset(accent_rgb, surface_rgb) => {
                self.cancel_custom_color_input();
                self.config.ui_theme = UiThemeStyle::Custom;
                self.config.custom_theme.accent_rgb = accent_rgb;
                self.config.custom_theme.surface_rgb = surface_rgb;
                self.apply_theme_live();
                self.save_and_reload(s.toast_saved);
            }
            Action::SetCustomThemeMode(mode) => {
                self.config.ui_theme = UiThemeStyle::Custom;
                self.config.custom_theme.mode = mode;
                self.apply_theme_live();
                self.save_and_reload(s.toast_saved);
            }
            Action::SelectCustomColorTarget(field) => {
                self.commit_custom_color_input();
                self.custom_theme.edit_target = field;
                self.request_repaint();
            }
            Action::ResetCustomTheme => {
                self.cancel_custom_color_input();
                self.config.custom_theme = CustomThemeSpec::default();
                self.apply_theme_live();
                self.save_and_reload(s.toast_saved);
            }
            Action::SetUiLayout(layout) => {
                if self.config.ui_layout != layout {
                    self.config.ui_layout = layout;
                    self.viewport.scroll_y = 0.0;
                    self.overlays.card_menu = None;
                    self.save_and_reload(s.toast_saved);
                }
            }
            Action::ImportVideo => {
                return Some(DeferredUiTask::PickVideo {
                    hwnd: self.hwnd,
                    lang: self.lang,
                });
            }
            Action::ApplyVideo(path) => self.apply_video_to_target(path),
            Action::CreateGroup => {
                self.config.create_group(s.lbl_group_prefix);
                self.editing_group = true;
                self.save_and_reload(s.toast_group_created);
            }
            Action::SelectGroup(name) => {
                self.config.active_group = name.clone();
                if name.is_empty() {
                    self.editing_group = false;
                    self.save_and_reload(s.toast_saved);
                } else {
                    let pool = self.config.active_playlist_pool();
                    if pool.is_empty() {
                        self.editing_group = true;
                        self.save_and_reload(s.toast_group_created);
                    } else {
                        self.editing_group = false;
                        if pool.len() > 1 && self.config.playlist_interval_mins == 0 {
                            self.config.playlist_interval_mins = PLAYLIST_ON_VIDEO_END;
                        }
                        let cur = self.active_video_for_selected().to_string();
                        if !pool.iter().any(|p| p.eq_ignore_ascii_case(&cur)) {
                            let target = match self.config.playlist_order {
                                PlaylistOrder::Sequential => pool[0].clone(),
                                PlaylistOrder::Random => PlaylistScheduler::new()
                                    .pick_next(&pool, "", PlaylistOrder::Random)
                                    .unwrap_or_else(|| pool[0].clone()),
                            };
                            self.apply_video_to_target(target);
                        } else {
                            self.save_and_reload(s.toast_saved);
                        }
                    }
                }
            }
            Action::DeleteActiveGroup => {
                let name = self.config.active_group.clone();
                if !name.is_empty() {
                    self.config.delete_group(&name);
                    self.editing_group = false;
                    self.save_and_reload(s.toast_group_deleted);
                }
            }
            Action::ToggleGroupEditMode => {
                if self.config.active_group.is_empty() {
                    return None;
                }
                self.editing_group = !self.editing_group;
                if !self.editing_group {
                    let pool = self.config.active_playlist_pool();
                    if pool.len() > 1 && self.config.playlist_interval_mins == 0 {
                        self.config.playlist_interval_mins = PLAYLIST_ON_VIDEO_END;
                    }
                    let cur = self.active_video_for_selected().to_string();
                    if !pool.is_empty() && !pool.iter().any(|p| p.eq_ignore_ascii_case(&cur)) {
                        let target = match self.config.playlist_order {
                            PlaylistOrder::Sequential => pool[0].clone(),
                            PlaylistOrder::Random => PlaylistScheduler::new()
                                .pick_next(&pool, "", PlaylistOrder::Random)
                                .unwrap_or_else(|| pool[0].clone()),
                        };
                        self.apply_video_to_target(target);
                        return None;
                    }
                    self.save_and_reload(s.toast_saved);
                } else {
                    self.request_repaint();
                }
            }
            Action::PlayActiveGroup => {
                let pool = self.config.active_playlist_pool();
                if pool.is_empty() {
                    self.editing_group = true;
                    self.overlays.toast = Some(s.toast_group_empty.to_string());
                    self.request_repaint();
                } else {
                    self.editing_group = false;
                    if pool.len() > 1 && self.config.playlist_interval_mins == 0 {
                        self.config.playlist_interval_mins = PLAYLIST_ON_VIDEO_END;
                    }
                    let target = match self.config.playlist_order {
                        PlaylistOrder::Sequential => pool[0].clone(),
                        PlaylistOrder::Random => PlaylistScheduler::new()
                            .pick_next(&pool, "", PlaylistOrder::Random)
                            .unwrap_or_else(|| pool[0].clone()),
                    };
                    self.apply_video_to_target(target);
                }
            }
            Action::ToggleVideoInActiveGroup(path) => {
                if self.config.active_group.is_empty() {
                    return None;
                }
                let ord = self.config.toggle_video_in_active_group(&path);
                let msg = match ord {
                    Some(n) => format!("{} (#{})", s.toast_group_added, n),
                    None => s.toast_group_removed.to_string(),
                };
                self.save_and_reload(&msg);
            }
            Action::ClearActiveGroup => {
                self.config.clear_active_group_videos();
                self.editing_group = true;
                self.save_and_reload(s.toast_saved);
            }
            Action::NextInGroup => {
                let pool = self.config.manual_next_pool();
                let cur = self.active_video_for_selected().to_string();
                let mut sched = PlaylistScheduler::new();
                if let Some(next) = sched.pick_next(&pool, &cur, self.config.playlist_order) {
                    self.apply_video_to_target(next);
                    self.overlays.toast = Some(s.toast_switched_next.to_string());
                    self.request_repaint();
                } else {
                    self.send_ipc_async_and_refresh("NEXT", false);
                    self.overlays.toast = Some(s.toast_switched_next.to_string());
                    self.request_repaint();
                }
            }
            Action::RemoveLibraryVideo(path) => {
                self.config.remove_from_library(&path);
                self.copy_meta.remove(&path.to_ascii_lowercase());
                self.missing_paths.retain(|m| !m.eq_ignore_ascii_case(&path));
                self.renderer
                    .prune_thumbnails(&self.config.library, BRAND_ICON_KEY);
                self.thumbs.prune(&self.config.library);
                self.save_and_reload(s.toast_saved);
            }
            Action::CleanMissingVideos => {
                let removed = self.config.prune_missing_library();
                self.refresh_missing_paths();
                self.renderer
                    .prune_thumbnails(&self.config.library, BRAND_ICON_KEY);
                self.thumbs.prune(&self.config.library);
                if removed > 0 {
                    self.save_and_reload(s.toast_cleaned_missing);
                } else {
                    self.request_repaint();
                }
            }
            Action::ConfirmCompressPrompt => {
                if let Some(prompt) = self.overlays.oversize_prompt.take() {
                    let target = if self.config.import_resolution == ImportResolution::Original {
                        ImportResolution::P1440
                    } else {
                        self.config.import_resolution
                    };
                    self.start_mp4_convert_batch(vec![prompt.path], target, true, false);
                }
            }
            Action::DismissCompressPrompt => {
                self.overlays.oversize_prompt = None;
                self.request_repaint();
            }
            Action::SetScaleMode(m) => {
                self.config.scale_mode = m;
                self.save_and_reload(s.toast_saved);
            }
            Action::SetCoverOffsetX(v) => {
                let active_path = self.config.video_path.clone();
                if !active_path.is_empty() {
                    self.config.set_cover_offset_for(&active_path, v);
                    self.save_and_reload(s.toast_saved);
                }
            }
            Action::SetCoverOffsetY(v) => {
                let active_path = self.config.video_path.clone();
                if !active_path.is_empty() {
                    self.config.set_cover_offset_y_for(&active_path, v);
                    self.save_and_reload(s.toast_saved);
                }
            }
            Action::SetFpsCap(fps) => {
                self.config.fps_cap = fps;
                self.save_and_reload(s.toast_saved);
            }
            Action::SetSpeedPercent(spd) => {
                self.config.speed_percent = spd;
                self.save_and_reload(s.toast_saved);
            }
            Action::SetDimPercent(dim) => {
                self.config.dim_percent = dim;
                self.save_and_reload(s.toast_saved);
            }
            Action::PreviewScreensaver => {
                self.send_ipc_async_and_refresh("PREVIEW_SCREENSAVER", true);
            }
            Action::ToggleScreensaverClock => {
                self.config.screensaver_show_clock = !self.config.screensaver_show_clock;
                self.start_toggle_anim(
                    TOGGLE_ID_SCREENSAVER_CLOCK,
                    self.config.screensaver_show_clock,
                );
                self.save_and_reload(s.toast_saved);
            }
            Action::ToggleTranscodeCrop => {
                self.config.transcode_crop_to_cover = !self.config.transcode_crop_to_cover;
                self.start_toggle_anim(TOGGLE_ID_TRANSCODE_CROP, self.config.transcode_crop_to_cover);
                self.save_and_reload(s.toast_saved);
            }
            Action::SetOcclusionMode(m) => {
                self.config.occlusion_mode = m;
                self.save_and_reload(s.toast_saved);
            }
            Action::SetHibernateDelay(secs) => {
                self.config.hibernate_delay_secs = secs;
                self.save_and_reload(s.toast_saved);
            }
            Action::ToggleHibernateFullscreen => {
                self.config.hibernate_on_fullscreen = !self.config.hibernate_on_fullscreen;
                self.start_toggle_anim(TOGGLE_ID_FS_HIBERNATE, self.config.hibernate_on_fullscreen);
                self.save_and_reload(s.toast_saved);
            }
            Action::TogglePauseBatterySaver => {
                self.config.pause_on_battery_saver = !self.config.pause_on_battery_saver;
                self.start_toggle_anim(TOGGLE_ID_BATTERY_SAVER, self.config.pause_on_battery_saver);
                self.save_and_reload(s.toast_saved);
            }
            Action::ToggleSyncStatic => {
                let turning_off = self.config.sync_static_wallpaper;
                self.config.sync_static_wallpaper = !self.config.sync_static_wallpaper;
                self.start_toggle_anim(TOGGLE_ID_STATIC_SYNC, self.config.sync_static_wallpaper);
                let msg = if turning_off && !self.config.original_static_wallpaper.is_empty() {
                    s.toast_static_restored
                } else {
                    s.toast_saved
                };
                self.save_and_reload(msg);
            }
            Action::ToggleHotkeys => {
                self.config.hotkeys_enabled = !self.config.hotkeys_enabled;
                self.start_toggle_anim(TOGGLE_ID_HOTKEYS, self.config.hotkeys_enabled);
                self.save_and_reload(s.toast_saved);
            }
            Action::SetBatteryPolicy(p) => {
                self.config.battery_policy = p;
                self.save_and_reload(s.toast_saved);
            }
            Action::SetPlaylistInterval(mins) => {
                self.config.playlist_interval_mins = mins;
                self.save_and_reload(s.toast_saved);
            }
            Action::SetPlaylistOrder(order) => {
                self.config.playlist_order = order;
                // Automatically enable end-of-video switching when picking Loop/Shuffle from Off
                // with 2+ videos available, so clicking Random/Loop immediately takes effect!
                if self.config.playlist_interval_mins == 0
                    && self.config.active_playlist_pool().len() > 1
                {
                    self.config.playlist_interval_mins = PLAYLIST_ON_VIDEO_END;
                }
                self.save_and_reload(s.toast_saved);
            }
            Action::TogglePreferIgpu => {
                self.config.prefer_igpu = !self.config.prefer_igpu;
                self.start_toggle_anim(TOGGLE_ID_PREFER_IGPU, self.config.prefer_igpu);
                self.save_and_reload(s.toast_saved);
            }
            Action::ToggleEcoQos => {
                self.config.eco_qos = !self.config.eco_qos;
                self.start_toggle_anim(TOGGLE_ID_ECO_QOS, self.config.eco_qos);
                self.save_and_reload(s.toast_saved);
            }
            Action::ToggleForceHibernateApp(proc_name) => {
                toggle_app_rule(&mut self.config.force_hibernate_apps, &proc_name);
                self.save_and_reload(s.toast_saved);
            }
            Action::ToggleIgnoreOcclusionApp(proc_name) => {
                toggle_app_rule(&mut self.config.ignore_occlusion_apps, &proc_name);
                self.save_and_reload(s.toast_saved);
            }
            Action::PickBlacklistExe => {
                return Some(DeferredUiTask::PickBlacklistExe {
                    hwnd: self.hwnd,
                    lang: self.lang,
                });
            }
            Action::PickWhitelistExe => {
                return Some(DeferredUiTask::PickWhitelistExe {
                    hwnd: self.hwnd,
                    lang: self.lang,
                });
            }
            Action::RefreshRunningApps => {
                self.running_apps = enumerate_running_window_apps();
                self.request_repaint();
            }
            Action::ToggleAutostart => {
                let target = !self.config.autostart;
                if set_autostart_enabled(target) {
                    self.config.autostart = target;
                    self.start_toggle_anim(TOGGLE_ID_AUTOSTART, target);
                    self.save_and_reload(s.toast_saved);
                }
            }
            Action::ToggleManualPause => {
                if self.telemetry.is_none() {
                    self.config.manual_paused = false;
                    self.save_ui_config();
                    if self.ensure_daemon_running() {
                        self.overlays.toast = Some(s.toast_engine_started.to_string());
                    }
                    self.request_repaint();
                } else {
                    self.config.manual_paused = !self.config.manual_paused;
                    self.save_and_reload(s.toast_saved);
                }
            }
            Action::StartDaemon => {
                self.config.manual_paused = false;
                self.save_ui_config();
                if self.ensure_daemon_running() {
                    self.overlays.toast = Some(s.toast_engine_started.to_string());
                } else {
                    self.overlays.toast = Some(s.toast_saved_offline.to_string());
                }
                self.request_repaint();
            }
            Action::InstallToMachine => {
                if !self.jobs.installing {
                    self.jobs.installing = true;
                    let autostart = self.config.autostart;
                    let relaunch = self.telemetry.is_some();
                    let (tx, rx) = mpsc::channel();
                    self.jobs.install_rx = Some(rx);
                    let hwnd_raw = self.hwnd.0 as isize;
                    std::thread::spawn(move || {
                        let res = install_self(autostart, relaunch);
                        let _ = tx.send(res);
                        unsafe {
                            let _ = PostMessageW(
                                HWND(hwnd_raw as *mut _),
                                WM_INSTALL_DONE,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    });
                    self.request_repaint();
                }
            }
            Action::DismissInstallBanner => {
                self.config.dismiss_install_banner = true;
                self.save_ui_config();
                self.request_repaint();
            }
            Action::OpenInstallFolder => open_install_folder(),
            Action::OpenReleases => open_releases_page(),
            Action::OpenGithubStar => {
                open_github_star_page();
                self.config.star_prompt_dismissed = true;
                self.overlays.star_prompt_open = false;
                self.overlays.star_modal_rect = None;
                self.save_and_reload(s.toast_star_thanks);
            }
            Action::ShareProject => {
                if copy_text_to_clipboard(GITHUB_REPO_URL) {
                    self.overlays.toast = Some(s.toast_share_copied.to_string());
                    self.request_repaint();
                }
            }
            Action::CopyDiagnostics => {
                let mut report = format_diagnostics_report(
                    &self.config,
                    self.telemetry.as_ref(),
                    self.renderer.dpi,
                );
                let flight = ipc::query_diagnostics();
                let last_crash = std::fs::read_to_string(AppConfig::config_dir().join("last_crash.txt"))
                    .ok()
                    .filter(|c| !c.trim().is_empty());
                append_diagnostics_extras(&mut report, flight.as_deref(), last_crash.as_deref());
                if copy_text_to_clipboard(&report) {
                    self.overlays.toast = Some(s.toast_diag_copied.to_string());
                    self.request_repaint();
                }
            }
            Action::WindowMinimize => unsafe {
                let _ = ShowWindow(self.hwnd, SW_MINIMIZE);
            },
            Action::WindowToggleMaximize => unsafe {
                let cmd = if IsZoomed(self.hwnd).as_bool() {
                    SW_RESTORE
                } else {
                    SW_MAXIMIZE
                };
                let _ = ShowWindow(self.hwnd, cmd);
            },
            Action::WindowClose => unsafe {
                let _ = PostMessageW(self.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            },
            Action::StarPromptAccept | Action::StarPromptLater | Action::StarPromptDismiss => {
                self.handle_star_modal_action(action);
            }
            Action::ReattachDesktop => {
                self.send_ipc_async_and_refresh("REATTACH", false);
                self.overlays.toast = Some(s.toast_reattached.to_string());
                self.request_repaint();
            }
            Action::TrimVram => {
                self.send_ipc_async_and_refresh("TRIM", false);
                self.overlays.toast = Some(s.toast_trimmed.to_string());
                self.request_repaint();
            }
            Action::QuitDaemon => {
                let _ = ipc::send_command("QUIT");
                unsafe {
                    PostQuitMessage(0);
                }
            }
            Action::ToggleInfo(text, ax, ay) => {
                let same = self
                    .overlays.active_info
                    .as_ref()
                    .is_some_and(|(cur, _, _)| cur == &text);
                if same {
                    self.overlays.active_info = None;
                } else {
                    self.overlays.active_info = Some((text, ax, ay));
                }
                self.request_repaint();
            }
            Action::OpenCardMenu(path, ax, ay) => {
                self.open_card_context_menu(path, ax, ay);
            }
            Action::OpenGroupMenu(ax, ay) => {
                self.open_group_context_menu(ax, ay);
            }
            Action::CardMenuExec(cmd) => {
                self.handle_card_menu_cmd(cmd);
            }
        }
        None
    }

    pub(super) fn handle_star_modal_action(&mut self, action: Action) {
        let s = tr(self.lang);
        let live_secs = self
            .telemetry
            .as_ref()
            .map(|t| t.usage_seconds)
            .unwrap_or(0);
        match action {
            Action::StarPromptAccept => {
                open_github_star_page();
                self.config.usage_seconds = self.config.usage_seconds.max(live_secs);
                self.config.star_prompt_dismissed = true;
                self.overlays.star_prompt_open = false;
                self.overlays.star_modal_rect = None;
                self.last_hover_idx = None;
                self.save_and_reload(s.toast_star_thanks);
            }
            Action::StarPromptLater => {
                self.config.snooze_star_prompt(live_secs);
                self.overlays.star_prompt_open = false;
                self.overlays.star_modal_rect = None;
                self.last_hover_idx = None;
                self.save_ui_config();
                self.send_ipc_async_and_refresh("RELOAD", false);
                self.request_repaint();
            }
            Action::StarPromptDismiss => {
                self.config.usage_seconds = self.config.usage_seconds.max(live_secs);
                self.config.star_prompt_dismissed = true;
                self.overlays.star_prompt_open = false;
                self.overlays.star_modal_rect = None;
                self.last_hover_idx = None;
                self.save_ui_config();
                self.send_ipc_async_and_refresh("RELOAD", false);
                self.request_repaint();
            }
            _ => {}
        }
    }

}

/// Safely moves a local wallpaper file into the Windows Recycle Bin (`FOF_ALLOWUNDO`) without
/// showing system dialogs. Must run on a background worker thread, never on the UI thread.
fn move_file_to_recycle_bin(path: &str) -> Result<(), String> {
    if !Path::new(path).exists() {
        return Ok(());
    }
    let mut wide: Vec<u16> = path.encode_utf16().collect();
    wide.push(0);
    wide.push(0); // SHFileOperationW requires a double-null-terminated path list

    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let mut op = SHFILEOPSTRUCTW {
            wFunc: FO_DELETE,
            pFrom: PCWSTR(wide.as_ptr()),
            fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT).0 as u16,
            ..Default::default()
        };
        let rc = SHFileOperationW(&mut op);
        let aborted = op.fAnyOperationsAborted.as_bool();
        if com_ok {
            CoUninitialize();
        }
        if rc == 0 && !aborted && !Path::new(path).exists() {
            Ok(())
        } else {
            Err(format!("SHFileOperationW failed (code={})", rc))
        }
    }
}
