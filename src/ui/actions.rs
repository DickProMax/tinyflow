use super::*;

// One drop may include immediately available MP4s and files that need probing.
#[derive(Default)]
struct VideoBatch {
    pending: Vec<String>,
    ready_count: usize,
    errors: Vec<String>,
}

impl VideoBatch {
    fn single(path: String) -> Self {
        Self { pending: vec![path], ..Self::default() }
    }
}

fn video_error(path: &str, reason: &str) -> String {
    let file = Path::new(path).file_name().and_then(|f| f.to_str()).unwrap_or(path);
    format!("{file} · {reason}")
}

impl SettingsApp {
    pub(super) fn video_job_busy(&self) -> bool {
        self.jobs.optimizing || self.jobs.delete_rx.is_some()
    }

    pub(super) fn card_command_busy(&self, cmd: CardMenuCmd) -> bool {
        self.video_job_busy() && matches!(
            cmd,
            CardMenuCmd::OptimizeAdaptive | CardMenuCmd::Compress(_)
                | CardMenuCmd::CleanDerivedCopies | CardMenuCmd::DeleteFile
        )
    }

    fn adaptive_label(&self) -> String {
        let s = tr(self.lang);
        let mode = match self.config.playback_mode {
            PlaybackMode::LowUsage => s.opt_mode_low,
            PlaybackMode::Balanced => s.opt_mode_balanced,
            PlaybackMode::HighFidelity => s.opt_mode_fidelity,
        };
        format!("{} · {}", s.ctx_adaptive, mode)
    }

    pub(super) fn open_card_context_menu(&mut self, path: String, anchor_x: f32, anchor_y: f32) {
        use crate::player::transcode::{
            classify_copy_variant, existing_copy_for_preset,
            lower_compression_presets, CopyVariantKind,
        };
        let s = tr(self.lang);
        let mut items = Vec::new();
        let mut variant_paths: Vec<String> = Vec::new();

        let active_video = self.active_video_for_selected().to_string();
        let families = self.config.wallpaper_families();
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

        // Refresh only this card at the point of interaction. Painting uses the
        // same cached availability to choose the target without disk I/O.
        for member in &family_members {
            if Path::new(member).is_file() {
                self.missing_paths.remove(member);
            } else {
                self.missing_paths.insert(member.clone());
            }
        }
        let source_opt = source_opt.filter(|source| !self.missing_paths.contains(source));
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
        let mut loading = false;
        // 1. Original source option (if source exists in this family)
        if let Some(ref src_path) = source_opt {
            let (meta, w, h) = match self.media.request(src_path) {
                Some(details) => (details.label.as_str(), details.info.width, details.info.height),
                None => {
                    loading = true;
                    ("", 0, 0)
                }
            };
            push_variant_switch(
                &mut items,
                &mut variant_paths,
                format!("{} ({})", s.ctx_variant_source, meta),
                src_path.clone(),
            );
            added_variant_section = true;
            items.push(CardMenuItem {
                label: self.adaptive_label(),
                cmd: Some(CardMenuCmd::OptimizeAdaptive),
                disabled: false,
                danger: false,
            });

            // 2. Derived performance presets: instant switch if copy already exists (in library or on disk),
            // or one-click Media Foundation transcode if not yet generated.
            let mut presets_to_check: Vec<(ImportResolution, &str, &str)> = Vec::new();
            let stem_lower = Path::new(src_path)
                .file_stem()
                .and_then(|st| st.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if !is_mp4_file(Path::new(src_path)) || !stem_lower.ends_with("_orig") {
                presets_to_check.push((
                    ImportResolution::Original,
                    s.ctx_remaster_orig,
                    s.ctx_variant_orig,
                ));
            }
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
                            .find(|(k, p)| *k == want && !self.missing_paths.contains(p))
                            .map(|(_, p)| p.clone())
                    })
                    .or_else(|| {
                        existing_copy_for_preset(Path::new(src_path), preset)
                            .map(|p| p.to_string_lossy().to_string())
                    });
                if let Some(copy_path) = existing {
                    // A matching filename on disk permits a manual switch.
                    // Only registered family members qualify for cleanup.
                    let Some(details) = self.media.request(&copy_path) else {
                        loading = true;
                        continue;
                    };
                    push_variant_switch(
                        &mut items,
                        &mut variant_paths,
                        format!("{} ({})", switch_tag, details.label),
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
                if self.missing_paths.contains(mpath) {
                    continue;
                }
                let tag = match kind {
                    CopyVariantKind::OrigLowVram => s.ctx_variant_orig,
                    _ => kind.short_tag(),
                };
                let Some(details) = self.media.request(mpath) else {
                    loading = true;
                    continue;
                };
                push_variant_switch(
                    &mut items,
                    &mut variant_paths,
                    format!("{} ({})", tag, details.label),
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

        let target_path = family
            .as_ref()
            .map(|f| self.card_selection(f).path.clone())
            .unwrap_or(path);
        let missing = self.missing_paths.contains(&target_path);

        items.push(CardMenuItem {
            label: s.ctx_apply_wall.to_string(),
            cmd: Some(CardMenuCmd::Apply),
            disabled: missing,
            danger: false,
        });
        items.push(CardMenuItem {
            label: s.ctx_reveal_file.to_string(),
            cmd: Some(CardMenuCmd::Reveal),
            disabled: missing,
            danger: false,
        });
        items.push(CardMenuItem {
            label: String::new(),
            cmd: None,
            disabled: true,
            danger: false,
        });
        // A moved source can still be listed. Keep one registered file.
        cleanable_copies.retain(|copy| !self.missing_paths.contains(copy));
        let surviving_fallback = surviving_fallback
            .filter(|path| !self.missing_paths.contains(path))
            .or_else(|| cleanable_copies.first().cloned());
        if let Some(keep) = &surviving_fallback {
            cleanable_copies.retain(|copy| !copy.eq_ignore_ascii_case(keep));
        }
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
            disabled: missing,
            danger: true,
        });

        // Don't shift a destructive command under the pointer as variants arrive.
        if loading {
            items.clear();
            items.push(CardMenuItem {
                label: s.loading_file_info.into(),
                cmd: None,
                disabled: true,
                danger: false,
            });
        }
        self.overlays.active_info = None;
        self.overlays.card_menu = Some(CardContextMenu {
            loading,
            source_path: source_opt,
            target_path,
            variant_paths,
            family_members,
            cleanable_copies,
            surviving_fallback,
            anchor_x,
            anchor_y,
            rect: rect(0.0, 0.0, 0.0, 0.0),
            items,
            confirm_cmd: None,
            selected: None,
            scroll_y: 0.0,
            max_scroll: 0.0,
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
            loading: false,
            source_path: None,
            target_path: String::new(),
            variant_paths: Vec::new(),
            family_members: Vec::new(),
            cleanable_copies: Vec::new(),
            surviving_fallback: None,
            anchor_x,
            anchor_y,
            rect: rect(0.0, 0.0, 0.0, 0.0),
            items,
            confirm_cmd: None,
            selected: None,
            scroll_y: 0.0,
            max_scroll: 0.0,
        });
        self.request_repaint();
    }

    pub(super) fn handle_card_menu_cmd(&mut self, cmd: CardMenuCmd) {
        // A drop can start a background job while the menu is already open.
        if self.card_command_busy(cmd) {
            self.overlays.card_menu = None;
            self.show_error(tr(self.lang).toast_video_busy);
            return;
        }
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
        let path = menu.target_path;
        let s = tr(self.lang);

        if matches!(cmd, CardMenuCmd::Reveal | CardMenuCmd::DeleteFile)
            && !Path::new(&path).is_file()
        {
            self.refresh_missing_paths();
            self.show_error(s.toast_missing_file);
            return;
        }
        match cmd {
            CardMenuCmd::OptimizeAdaptive | CardMenuCmd::Compress(_) => {
                let Some(source) = menu.source_path.filter(|p| Path::new(p).is_file()) else {
                    self.refresh_missing_paths();
                    self.show_error(s.toast_missing_file);
                    return;
                };
                let kind = match cmd {
                    CardMenuCmd::Compress(preset) => VideoJob::Export(preset),
                    _ => VideoJob::Adaptive,
                };
                self.start_video_job(VideoBatch::single(source), kind, true);
            }
            CardMenuCmd::ApplyVariant(idx) => {
                if let Some(target) = menu.variant_paths.get(idx).cloned() {
                    self.apply_video_to_target(target);
                }
            }
            CardMenuCmd::Apply => {
                self.apply_family_video(path);
            }
            CardMenuCmd::Reveal => {
                if let Err(err) = std::process::Command::new("explorer.exe")
                    .arg(format!("/select,{}", path))
                    .spawn()
                {
                    self.show_error(err.to_string());
                }
                self.request_repaint();
            }
            CardMenuCmd::CleanDerivedCopies => {
                let Some(keep) = menu.surviving_fallback.filter(|path| Path::new(path).is_file()) else {
                    self.refresh_missing_paths();
                    self.show_error(s.toast_missing_file);
                    return;
                };
                self.recycle_wallpapers(menu.cleanable_copies, Some(keep));
            }
            CardMenuCmd::RemoveFromLibrary => {
                let members = if menu.family_members.is_empty() {
                    vec![path]
                } else {
                    menu.family_members
                };
                for m in &members {
                    self.config.remove_from_library(m);
                    self.media.invalidate(m);
                    self.missing_paths.retain(|x| !x.eq_ignore_ascii_case(m));
                }
                self.renderer
                    .prune_thumbnails(&self.config.library, BRAND_ICON_KEY);
                self.thumbs.prune(&self.config.library);
                self.save_and_reload(s.toast_saved);
            }
            CardMenuCmd::DeleteFile => {
                self.recycle_wallpapers(vec![path], None);
            }
            CardMenuCmd::ClearGroup => {
                let _ = self.execute_action(Action::ClearActiveGroup);
            }
            CardMenuCmd::DeleteGroup => {
                let _ = self.execute_action(Action::DeleteActiveGroup);
            }
        }
    }

    fn recycle_wallpapers(&mut self, paths: Vec<String>, keep: Option<String>) {
        if paths.is_empty() {
            return;
        }
        let mut result = RecycleResult {
            cleanup: keep.is_some(),
            ..RecycleResult::default()
        };
        // Release the decoder's file handle without removing any library or group entries.
        let active = self.config.video_path.clone();
        if paths.iter().any(|p| p.eq_ignore_ascii_case(&active)) {
            let fallback = keep.unwrap_or_else(|| {
                let mut remaining = self.config.clone();
                remaining.remove_from_library(&active);
                crate::player::transcode::preferred_sibling(&remaining, &active)
                    .unwrap_or(remaining.video_path)
            });
            result.playback_switch = Some((active, fallback.clone()));
            self.config.video_path = fallback;
        }
        if !self.save_ui_config() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.jobs.delete_rx = Some(rx);
        self.request_repaint();
        let hwnd_raw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            if result.playback_switch.is_some() {
                let _ = ipc::send_command("RELOAD");
            }
            for path in paths {
                let mut recycled = false;
                for attempt in 0..6 {
                    if attempt > 0 {
                        std::thread::sleep(std::time::Duration::from_millis(120));
                    }
                    if move_file_to_recycle_bin(&path).is_ok() {
                        recycled = true;
                        break;
                    }
                }
                if recycled {
                    result.removed.push(path);
                } else {
                    result.failed.push(path);
                }
            }
            let _ = tx.send(result);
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

    pub(super) fn handle_delete_done(&mut self) {
        let Some(rx) = self.jobs.delete_rx.as_ref() else { return };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.jobs.delete_rx = None;
                self.show_error(tr(self.lang).toast_file_delete_failed);
                return;
            }
        };
        self.jobs.delete_rx = None;
        // A tray action or another edit may have changed the selection while the shell was busy.
        let saved = AppConfig::update_on_disk(|disk| result.apply_to(disk));
        match saved {
            Ok(disk) => self.adopt_job_config(disk),
            Err(err) => {
                self.refresh_missing_paths();
                self.report_save_error(err);
                return;
            }
        }
        for path in &result.removed {
            self.media.invalidate(path);
            self.missing_paths.retain(|p| !p.eq_ignore_ascii_case(path));
            if self.overlays.oversize_prompt.as_ref().is_some_and(|p| p.path.eq_ignore_ascii_case(path)) {
                self.overlays.oversize_prompt = None;
            }
        }
        self.renderer.prune_thumbnails(&self.config.library, BRAND_ICON_KEY);
        self.thumbs.prune(&self.config.library);
        self.send_ipc_async_and_refresh("RELOAD", false);
        let s = tr(self.lang);
        if let Some(path) = result.failed.first() {
            self.show_error(video_error(path, s.toast_file_delete_failed));
        } else {
            self.show_toast(if result.cleanup { s.toast_cleaned_derived } else { s.toast_file_deleted });
        }
    }

    fn adopt_job_config(&mut self, disk: AppConfig) {
        // A file job may finish while a slider or color value is still being edited.
        let mut current = disk.clone();
        self.config.merge_diff_onto(&self.last_saved_config, &mut current);
        self.last_saved_config = disk;
        self.config = current;
    }

    fn report_save_error(&mut self, err: std::io::Error) {
        self.show_error(format!("{} · {err}", tr(self.lang).toast_save_failed));
    }

    pub(super) fn save_ui_config(&mut self) -> bool {
        if let Err(err) = self.config.save_diff_from(&mut self.last_saved_config) {
            // A failed diff must not be retried by an unrelated edit or
            // trigger a reload, wallpaper change or file deletion.
            let library_changed = self.config.library != self.last_saved_config.library;
            let autostart_changed = self.config.autostart != self.last_saved_config.autostart;
            if self.config.active_group != self.last_saved_config.active_group {
                self.editing_group = false;
            }
            self.config.clone_from(&self.last_saved_config);
            if autostart_changed {
                // Windows stores this independently of config.ini.
                self.config.autostart = crate::config::is_autostart_enabled();
            }
            if library_changed {
                self.refresh_missing_paths();
            }
            self.anims.toggles.clear();
            let lang = self.config.language.resolve();
            if self.lang != lang {
                self.lang = lang;
                self.renderer.set_language(lang);
            }
            self.apply_theme_live();
            self.report_save_error(err);
            return false;
        }
        true
    }

    pub(super) fn save_and_reload(&mut self, toast_msg: &str) -> bool {
        if !self.save_ui_config() {
            return false;
        }
        self.reload_after_save(toast_msg);
        true
    }

    fn reload_after_save(&mut self, toast_msg: &str) {
        self.show_toast(if self.telemetry.is_some() {
            toast_msg
        } else {
            tr(self.lang).toast_saved_offline
        });
        self.send_ipc_async_and_refresh("RELOAD", false);
        self.request_repaint();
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

    fn check_imported_wallpaper(&mut self) {
        self.overlays.oversize_prompt = None;
        if self.jobs.close_after_work {
            return;
        }
        if let Some(preset) = self.config.suggested_resolution() {
            self.media.check_import(&self.config.video_path, preset, self.config.playback_mode);
        }
    }

    fn refresh_imported_path(&mut self, path: &str) {
        let key = path.to_ascii_lowercase();
        self.thumbs.invalidate(&key);
        self.renderer.evict_thumbnail(&key);
        self.media.invalidate(path);
        self.missing_paths.retain(|m| !m.eq_ignore_ascii_case(path));
    }

    pub(super) fn handle_media_ready(&mut self) {
        if let Some(prompt) = self.media.collect() {
            if prompt.applies_to(&self.config) && !self.editing_group {
                self.overlays.oversize_prompt = Some(prompt);
            }
        }
        if let Some(menu) = self.overlays.card_menu.as_ref().filter(|menu| menu.loading) {
            self.open_card_context_menu(menu.target_path.clone(), menu.anchor_x, menu.anchor_y);
        }
        self.request_repaint();
    }

    pub(super) fn import_paths(&mut self, paths: Vec<String>) {
        let mut ready_mp4s = Vec::new();
        let mut batch = VideoBatch::default();
        let s = tr(self.lang);
        for p in paths {
            if !is_supported_video_file(Path::new(&p)) {
                batch.errors.push(video_error(&p, s.toast_unsupported));
            } else if !Path::new(&p).is_file() {
                batch.errors.push(video_error(&p, s.toast_missing_file));
            } else if is_mp4_file(Path::new(&p)) {
                ready_mp4s.push(p);
            } else {
                batch.pending.push(p);
            }
        }
        // Reject a busy mixed drop as a unit, before applying any MP4.
        if self.jobs.delete_rx.is_some() || (self.jobs.optimizing && !batch.pending.is_empty()) {
            self.show_error(s.toast_video_busy);
            return;
        }
        batch.ready_count = ready_mp4s.len();
        for path in &ready_mp4s {
            self.refresh_imported_path(path);
            self.config.add_to_library(path);
        }
        self.renderer
            .prune_thumbnails(&self.config.library, BRAND_ICON_KEY);
        self.thumbs.prune(&self.config.library);

        let in_group_edit = self.editing_group && !self.config.active_group.is_empty();
        if !ready_mp4s.is_empty() {
            if in_group_edit {
                let msg = tr(self.lang).toast_saved;
                if !self.save_and_reload(msg) {
                    return;
                }
            } else if let Some(first) = ready_mp4s.first().cloned() {
                if !self.apply_video_to_target(first) {
                    return;
                }
                self.check_imported_wallpaper();
            }
            self.request_repaint();
        }

        if batch.pending.is_empty() {
            self.report_video_errors(batch.ready_count, &batch.errors);
        } else {
            // Probe source playback in the existing background job before considering conversion.
            let apply_first = ready_mp4s.is_empty() && !in_group_edit;
            self.start_video_job(batch, VideoJob::Import, apply_first);
        }
    }

    fn report_video_errors(&mut self, success: usize, errors: &[String]) {
        let Some(first) = errors.first() else { return };
        if success == 0 && errors.len() == 1 {
            self.show_error(first.as_str());
        } else {
            let summary = tr(self.lang).toast_import_partial
                .replace("{ok}", &success.to_string())
                .replace("{failed}", &errors.len().to_string());
            self.show_error(format!("{summary} · {first}"));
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

    fn apply_family_video(&mut self, path: String) {
        if let Some(available) = self.config.available_variant(path.clone()) {
            self.apply_video_to_target(available);
        } else {
            self.missing_paths.insert(path);
            self.show_error(tr(self.lang).toast_missing_file);
        }
    }

    pub(super) fn apply_video_to_target(&mut self, path: String) -> bool {
        if !Path::new(&path).exists() {
            self.missing_paths.insert(path);
            self.show_error(tr(self.lang).toast_missing_file);
            return false;
        }
        // A source selected from the library already passed the import probe.
        self.config.add_to_library(&path);
        self.config.manual_paused = false;
        self.config.video_path = path;
        if !self.save_ui_config() {
            return false;
        }
        if self
            .overlays.oversize_prompt
            .as_ref()
            .is_some_and(|pr| !pr.path.eq_ignore_ascii_case(&self.config.video_path))
        {
            self.overlays.oversize_prompt = None;
        }
        self.missing_paths.remove(&self.config.video_path);
        self.notify_video_applied();
        true
    }

    fn notify_video_applied(&mut self) {
        if self.telemetry.is_some() {
            self.show_toast(tr(self.lang).toast_saved);
            self.send_ipc_async_and_refresh("RELOAD", false);
        } else {
            self.send_ipc_async_and_refresh("RELOAD", true);
        }
        self.request_repaint();
    }

    fn start_video_job(&mut self, batch: VideoBatch, kind: VideoJob, apply_first: bool) {
        let VideoBatch { pending: paths, ready_count, mut errors } = batch;
        if paths.is_empty() {
            return;
        }
        if self.video_job_busy() {
            self.show_error(tr(self.lang).toast_video_busy);
            return;
        }

        // Strict 1-copy-per-resolution check: reuse existing copies immediately without duplicating!
        let mut reused = Vec::new();
        let mut pending = Vec::new();
        for p in paths {
            // Imports and adaptive jobs evaluate the source before deciding whether to reuse a copy.
            let VideoJob::Export(preset) = kind else {
                pending.push(p);
                continue;
            };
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
                if first_reused.is_none() {
                    first_reused = Some(ex_str);
                }
            }
            if pending.is_empty() {
                let msg = tr(self.lang).toast_copy_exists;
                if apply_first {
                    if let Some(first) = first_reused {
                        if self.apply_video_to_target(first) {
                            self.show_toast(msg);
                            self.request_repaint();
                        }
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
        // Keep the index at the front so a long filename cannot hide batch progress.
        let labels = paths
            .iter()
            .enumerate()
            .map(|(idx, path)| {
                let name = Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or(path);
                let label = match kind {
                    VideoJob::Import => name.to_owned(),
                    VideoJob::Export(preset) => {
                        format!("{name} → {} MP4", preset.file_tag().to_ascii_uppercase())
                    }
                    VideoJob::Adaptive => format!("{} · {name}", self.adaptive_label()),
                };
                if paths.len() > 1 {
                    format!("{}/{} · {label}", idx + 1, paths.len())
                } else {
                    label
                }
            })
            .collect();
        let s = tr(self.lang);
        let toast = match kind {
            VideoJob::Import => (self.config.transcode_bitrate_percent > 0)
                .then(|| s.toast_converting_mp4.to_string()),
            VideoJob::Export(preset) => {
                let tag = preset.file_tag().to_ascii_uppercase();
                Some(format!("{} ({})", s.toast_optimizing, tag))
            }
            VideoJob::Adaptive => None,
        };
        self.jobs.optimize_rx = Some(rx);
        self.jobs.optimize_progress = Some(Arc::clone(&progress));
        self.jobs.optimize_labels = labels;
        self.jobs.wave_phase = 0.0;
        self.jobs.optimizing = true;
        unsafe {
            let _ = SetTimer(self.hwnd, TIMER_WAVE_ANIM, 50, None);
        }
        if let Some(message) = toast {
            self.show_toast(message);
        }
        self.request_repaint();

        let jobs = if kind == VideoJob::Adaptive {
            paths.into_iter().map(|path| (path, Default::default())).collect()
        } else {
            let display = self.telemetry
                .as_ref()
                .and_then(|t| t.primary.as_ref())
                .filter(|m| m.width > 1 && m.height > 1)
                .map(|m| (m.width as u32, m.height as u32));
            crate::player::transcode::TranscodeOptions::for_batch(&self.config, paths, display)
        };
        let initial_mode = self.config.playback_mode;
        let initial_selection = self.config.playback_selection();
        let prefer_igpu = self.config.prefer_igpu;
        let hwnd_raw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let results = match kind {
                VideoJob::Import => {
                    crate::player::transcode::import_videos(&jobs, prefer_igpu, None, Some(&progress))
                }
                VideoJob::Adaptive => jobs.iter()
                    .map(|(path, _)| {
                        crate::player::transcode::optimize_adaptive(
                            path, initial_mode, prefer_igpu, Some(&progress),
                        )
                    })
                    .collect(),
                VideoJob::Export(preset) => jobs.iter()
                    .enumerate()
                    .map(|(idx, (path, opts))| {
                        crate::player::transcode::transcode_to_mp4_with_options(
                            path,
                            preset,
                            *opts,
                            Some(&progress),
                            idx as u32,
                        )
                    })
                    .collect(),
            };
            let mut converted = Vec::new();
            for ((path, _), result) in jobs.iter().zip(results) {
                match result {
                    Ok(out) => converted.push(out),
                    Err(e) => errors.push(video_error(path, &e)),
                }
            }
            let adaptive_source = if kind == VideoJob::Adaptive {
                jobs.into_iter().next().map(|(path, _)| path)
            } else {
                None
            };
            let _ = tx.send(TranscodeJobResult {
                ready_count,
                adaptive_source,
                converted,
                errors,
                apply_first,
                initial_selection,
                kind,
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
        self.jobs.optimize_labels.clear();
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_WAVE_ANIM);
        }
        let Some(rx) = self.jobs.optimize_rx.take() else {
            return;
        };
        if let Ok(job) = rx.try_recv() {
            if let Some(first) = job.converted.first() {
                let mut current = false;
                let result = AppConfig::update_on_disk(|disk| {
                    if let Some(source) = &job.adaptive_source {
                        current = disk.finish_adaptive_job(source, &job.converted, &job.initial_selection);
                        return;
                    }
                    if job.kind == VideoJob::Export(ImportResolution::Original) {
                        disk.forget_adaptive_choices(first);
                    }
                    current = disk.finish_video_job(
                        &job.converted, &job.initial_selection, job.apply_first,
                    );
                });
                match result {
                    Ok(config) => self.adopt_job_config(config),
                    Err(err) => {
                        self.report_save_error(err);
                        return;
                    }
                }
                for path in &job.converted {
                    self.refresh_imported_path(&path.to_string_lossy());
                }
                let s = tr(self.lang);
                if job.apply_first && current {
                    if job.kind == VideoJob::Import {
                        self.check_imported_wallpaper();
                    } else {
                        self.overlays.oversize_prompt = None;
                    }
                    self.notify_video_applied();
                    let msg = match job.kind {
                        VideoJob::Import => is_mp4_file(first).then_some(s.toast_converted_ok),
                        VideoJob::Export(_) => Some(s.toast_optimized_ok),
                        VideoJob::Adaptive => {
                            if job.adaptive_source.as_deref().map(Path::new) == Some(first.as_path()) {
                                Some(s.toast_adaptive_source)
                            } else {
                                Some(s.toast_adaptive_copy)
                            }
                        }
                    };
                    if let Some(msg) = msg {
                        self.show_toast(msg);
                    }
                } else {
                    self.reload_after_save(s.toast_saved);
                }
            }
            self.report_video_errors(job.ready_count + job.converted.len(), &job.errors);
        }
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
                    self.viewport.tab_scroll[self.tab as usize] = self.viewport.scroll_y;
                    self.tab = tab;
                    self.viewport.scroll_y = self.viewport.tab_scroll[tab as usize];
                    self.overlays.active_info = None;
                    self.overlays.card_menu = None;
                    self.last_hover_idx = None;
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
                    if self.save_ui_config() {
                        self.viewport.tab_scroll[Tab::Wallpapers as usize] = 0.0;
                        if self.tab == Tab::Wallpapers {
                            self.viewport.scroll_y = 0.0;
                        }
                        self.overlays.card_menu = None;
                        self.request_repaint();
                    }
                }
            }
            Action::ImportVideo => {
                return Some(DeferredUiTask::PickVideo {
                    hwnd: self.hwnd,
                    lang: self.lang,
                });
            }
            Action::ApplyVideo(path) => self.apply_family_video(path),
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
                    self.show_error(s.toast_group_empty);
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
                    if self.apply_video_to_target(next) {
                        self.show_toast(s.toast_switched_next);
                        self.request_repaint();
                    }
                } else {
                    self.send_ipc_async_and_refresh("NEXT", false);
                    self.request_repaint();
                }
            }
            Action::RemoveLibraryVideo(path) => {
                self.config.remove_from_library(&path);
                self.media.invalidate(&path);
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
                if self.video_job_busy() {
                    self.show_error(s.toast_video_busy);
                    return None;
                }
                if let Some(prompt) = self.overlays.oversize_prompt.take() {
                    // A tray action can switch the active wallpaper while this banner is up.
                    if self.editing_group || !prompt.applies_to(&self.config)
                        || !prompt.applies_to(&AppConfig::load())
                    {
                        self.request_repaint();
                        return None;
                    }
                    if !Path::new(&prompt.path).is_file() {
                        self.refresh_missing_paths();
                        self.show_error(s.toast_missing_file);
                        return None;
                    }
                    self.start_video_job(VideoBatch::single(prompt.path), VideoJob::Export(prompt.preset), true);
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
            Action::SetPlaybackMode(mode) => {
                // A tray action or playlist advance may have changed the active wallpaper.
                match AppConfig::update_on_disk(|disk| disk.select_playback_mode(mode)) {
                    Ok(config) => {
                        self.last_saved_config = config.clone();
                        self.config = config;
                        self.overlays.oversize_prompt = None;
                        self.reload_after_save(s.toast_saved);
                    }
                    Err(err) => {
                        self.report_save_error(err);
                    }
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
                } else {
                    self.config.autostart = crate::config::is_autostart_enabled();
                    self.show_error(format!("{} · {}", s.tog_autostart, s.toast_save_failed));
                }
            }
            Action::ToggleManualPause if self.telemetry.is_some() => {
                self.config.manual_paused = !self.config.manual_paused;
                self.save_and_reload(s.toast_saved);
            }
            Action::ToggleManualPause | Action::StartDaemon => {
                self.config.manual_paused = false;
                if self.save_ui_config() {
                    self.overlays.toast = None;
                    self.send_ipc_async_and_refresh("RELOAD", true);
                }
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
                    self.show_toast(s.toast_share_copied);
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
                    self.show_toast(s.toast_diag_copied);
                    self.request_repaint();
                }
            }
            Action::WindowMinimize => {
                self.mouse_down = false;
                return Some(DeferredUiTask::ShowWindowCmd {
                    hwnd: self.hwnd,
                    cmd: SW_MINIMIZE,
                });
            }
            Action::WindowToggleMaximize => {
                self.mouse_down = false;
                let cmd = unsafe {
                    if IsZoomed(self.hwnd).as_bool() {
                        SW_RESTORE
                    } else {
                        SW_MAXIMIZE
                    }
                };
                return Some(DeferredUiTask::ShowWindowCmd {
                    hwnd: self.hwnd,
                    cmd,
                });
            }
            Action::WindowClose => unsafe {
                let _ = PostMessageW(self.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            },
            Action::StarPromptAccept | Action::StarPromptLater | Action::StarPromptDismiss => {
                self.handle_star_modal_action(action);
            }
            Action::ReattachDesktop => {
                self.send_ipc_async_and_refresh("REATTACH", false);
                self.request_repaint();
            }
            Action::TrimVram => {
                self.send_ipc_async_and_refresh("TRIM", false);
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
                if self.save_ui_config() {
                    self.send_ipc_async_and_refresh("RELOAD", false);
                }
                self.request_repaint();
            }
            Action::StarPromptDismiss => {
                self.config.usage_seconds = self.config.usage_seconds.max(live_secs);
                self.config.star_prompt_dismissed = true;
                self.overlays.star_prompt_open = false;
                self.overlays.star_modal_rect = None;
                self.last_hover_idx = None;
                if self.save_ui_config() {
                    self.send_ipc_async_and_refresh("RELOAD", false);
                }
                self.request_repaint();
            }
            _ => {}
        }
    }

}

impl RecycleResult {
    fn apply_to(&self, config: &mut AppConfig) {
        if let Some((original, temporary)) = &self.playback_switch {
            if config.video_path.eq_ignore_ascii_case(temporary)
                && self.failed.iter().any(|p| p.eq_ignore_ascii_case(original))
                && config.library.iter().any(|p| p.eq_ignore_ascii_case(original))
            {
                config.video_path.clone_from(original);
            }
        }
        // Every job is scoped to one family, which shares both framing coordinates.
        let Some(first) = self.removed.first() else { return };
        let x = config.cover_offset_for(first);
        let y = config.cover_offset_y_for(first);
        for path in &self.removed {
            config.remove_from_library(path);
        }
        if x != 50 || y != 50 {
            if let Some(survivor) = crate::player::transcode::preferred_sibling(config, first) {
                config.set_cover_offset_for(&survivor, x);
                config.set_cover_offset_y_for(&survivor, y);
            }
        }
    }
}

/// Safely moves a local wallpaper file into the Windows Recycle Bin (`FOF_ALLOWUNDO`) without
/// showing system dialogs. Must run on a background worker thread, never on the UI thread.
fn move_file_to_recycle_bin(path: &str) -> Result<(), String> {
    if !Path::new(path).is_file() {
        return Err("Expected a wallpaper file".into());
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
        if rc == 0 && !aborted && matches!(Path::new(path).try_exists(), Ok(false)) {
            Ok(())
        } else {
            Err(format!("SHFileOperationW failed (code={})", rc))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_recycle_keeps_failed_members_and_family_framing() {
        let source = "assets/default_sunset_waves_2k.mp4";
        let removed = "assets/default_sunset_waves_720p.mp4";
        let busy = "assets/default_sunset_waves_1080p.mp4";
        let mut config = AppConfig {
            video_path: source.into(),
            library: vec![source.into(), removed.into(), busy.into()],
            ..AppConfig::default()
        };
        config.create_group("Playlist");
        config.toggle_video_in_active_group(removed);
        config.toggle_video_in_active_group(busy);
        config.set_cover_offset_for(removed, 35);
        config.set_cover_offset_y_for(removed, 62);
        let result = RecycleResult {
            removed: vec![removed.into()],
            failed: vec![busy.into()],
            cleanup: true,
            playback_switch: Some((busy.into(), source.into())),
        };
        result.apply_to(&mut config);
        assert_eq!(config.library, [source, busy]);
        assert_eq!(config.active_playlist_pool(), [busy]);
        assert_eq!(config.video_path, busy);
        assert_eq!(config.active_cover_offset_x(), 35);
        assert_eq!(config.active_cover_offset_y(), 62);
    }

    #[test]
    fn failed_recycle_respects_a_new_playback_selection() {
        let mut config = AppConfig {
            video_path: "new.mp4".into(),
            library: vec!["old.mp4".into(), "temp.mp4".into(), "new.mp4".into()],
            ..AppConfig::default()
        };
        let result = RecycleResult {
            failed: vec!["old.mp4".into()],
            playback_switch: Some(("old.mp4".into(), "temp.mp4".into())),
            ..RecycleResult::default()
        };
        result.apply_to(&mut config);
        assert_eq!(config.video_path, "new.mp4");
        assert_eq!(config.library.len(), 3);
    }
}
