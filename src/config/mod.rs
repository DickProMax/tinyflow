pub mod autostart;
pub mod model;
pub mod playlist;
pub mod store;
pub mod trailer;

pub use autostart::{
    has_fast_autostart_task, is_autostart_enabled, set_autostart_enabled, set_autostart_for_exe,
};
pub use model::{
    format_hex_rgb, is_mp4_file, is_supported_video_file, parse_hex_rgb, AppConfig,
    BatteryPolicy, CustomThemeMode, CustomThemeSpec, ImportResolution, OcclusionMode,
    PlaybackMode, PlaybackSelection, PlaylistOrder, ScaleMode, UiLayout, UiThemeStyle,
    PLAYLIST_ON_BOOT, PLAYLIST_ON_VIDEO_END,
};
pub use playlist::PlaylistScheduler;
pub use store::atomic_replace_file;
pub use trailer::{
    copy_exe_stripped, inspect_exe_trailer, pack_exe_with_trailer, DEFAULT_WALLPAPER_FILENAME,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;
    use crate::i18n::LanguageSetting;
    use super::autostart::{current_windows_user_id, is_startup_approved_byte_enabled};
    use super::store::config_backup_path;
    use super::trailer::{extract_trailer_to_file, TRAILER_FOOTER_LEN};
    use std::collections::HashSet;

    #[test]
    fn finishing_a_video_job_respects_newer_playback_choices() {
        let paths = [std::env::current_exe().unwrap()];
        let mut cfg = AppConfig::default();
        let initial = cfg.playback_selection();
        cfg.select_playback_mode(PlaybackMode::HighFidelity);
        assert!(!cfg.finish_video_job(&paths, &initial, true));
        assert_eq!(cfg.library, [paths[0].to_string_lossy()]);
        let current = cfg.playback_selection();
        cfg.manual_paused = true;
        assert!(!cfg.finish_video_job(&paths, &current, true));
        assert!(cfg.manual_paused);
        cfg.manual_paused = false;
        cfg.video_path = "new.mp4".to_string();
        assert!(!cfg.finish_video_job(&paths, &current, true));
        assert_eq!(cfg.video_path, "new.mp4");
        let latest = cfg.playback_selection();
        assert!(cfg.finish_video_job(&paths, &latest, true));
        assert_eq!(cfg.video_path, paths[0].to_string_lossy());
    }

    #[test]
    fn mode_defaults_keep_manual_limits_across_reloads_and_legacy_configs() {
        let path = std::env::temp_dir().join(format!("tinyflow_modes_{}.ini", std::process::id()));
        fs::write(&path, "fps_cap=24\nbattery_policy=fps60\n").unwrap();
        let mut cfg = AppConfig::load_from_path(&path);
        assert_eq!(cfg.playback_mode, PlaybackMode::Balanced);
        assert_eq!((cfg.fps_cap, cfg.battery_policy), (24, BatteryPolicy::Fps60));

        for (mode, fps, battery, target) in [
            (PlaybackMode::LowUsage, 30, BatteryPolicy::Fps30, Some(ImportResolution::P1080)),
            (PlaybackMode::HighFidelity, 0, BatteryPolicy::Native, None),
            (PlaybackMode::Balanced, 60, BatteryPolicy::Fps30, Some(ImportResolution::P1440)),
        ] {
            cfg.select_playback_mode(mode);
            assert_eq!((cfg.fps_cap, cfg.battery_policy), (fps, battery));
            assert_eq!(cfg.suggested_resolution(), target);
            cfg.fps_cap = 24;
            cfg.battery_policy = BatteryPolicy::Fps60;
            cfg.save_to_path(&path).unwrap();
            cfg = AppConfig::load_from_path(&path);
            assert_eq!(cfg.playback_mode, mode);
            assert_eq!((cfg.fps_cap, cfg.battery_policy), (24, BatteryPolicy::Fps60));
        }
        cfg.battery_policy = BatteryPolicy::Pause;
        cfg.select_playback_mode(PlaybackMode::HighFidelity);
        assert_eq!(cfg.battery_policy, BatteryPolicy::Pause);
        fs::remove_file(config_backup_path(&path)).unwrap();
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn mode_selects_existing_copies_and_preserves_explicit_group_members() {
        let dir = std::env::temp_dir().join(format!("tinyflow_variants_{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let source = dir.join(DEFAULT_WALLPAPER_FILENAME);
        let copy = |preset| crate::player::transcode::family::compute_output_path(&source, preset);
        let files = [source.clone(), copy(ImportResolution::Original), copy(ImportResolution::P1080)];
        let [raw, full, hd] = files.each_ref().map(|p| p.to_string_lossy().into_owned());
        let mut cfg = AppConfig { video_path: raw.clone(), ..Default::default() };
        for file in &files {
            fs::write(file, b"test").unwrap();
            cfg.add_to_library(&file.to_string_lossy());
        }
        for (mode, path) in [
            (PlaybackMode::LowUsage, &hd),
            (PlaybackMode::Balanced, &full),
            (PlaybackMode::HighFidelity, &raw),
        ] {
            cfg.select_playback_mode(mode);
            assert_eq!(&cfg.video_path, path);
            assert_eq!(cfg.manual_next_pool(), vec![path.clone()]);
        }
        cfg.create_group("test");
        cfg.toggle_video_in_active_group(&raw);
        cfg.select_playback_mode(PlaybackMode::LowUsage);
        assert_eq!(cfg.video_path, raw);
        fs::remove_file(&hd).unwrap();
        assert_eq!(cfg.available_variant(hd), Some(full.clone()));
        fs::remove_file(full).unwrap();
        fs::remove_file(raw).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn adaptive_choices_survive_reload_and_do_not_cross_quality_modes() {
        use PlaybackMode::{Balanced, HighFidelity, LowUsage};

        let dir = std::env::temp_dir().join(format!("tinyflow_choices_{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let ini = dir.join("config.ini");
        let source = dir.join("海浪=1.mp4");
        let copy = dir.join("海浪=1_orig.mp4");
        let raw = source.to_string_lossy().into_owned();
        let full = copy.to_string_lossy().into_owned();
        fs::write(&source, b"source").unwrap();
        fs::write(&copy, b"copy").unwrap();
        let mut cfg = AppConfig { video_path: raw.clone(), ..Default::default() };
        cfg.add_to_library(&raw);
        cfg.select_playback_mode(LowUsage);
        let low = cfg.playback_selection();
        cfg.select_playback_mode(Balanced);
        assert!(!cfg.finish_adaptive_job(&raw, std::slice::from_ref(&copy), &low));
        cfg.select_playback_mode(HighFidelity);
        cfg.select_playback_mode(Balanced);
        assert_eq!(cfg.video_path, raw);

        let balanced = cfg.playback_selection();
        assert!(cfg.finish_adaptive_job(&raw, std::slice::from_ref(&source), &balanced));
        cfg.video_path.clear();
        cfg.save_to_path(&ini).unwrap();
        let mut cfg = AppConfig::load_from_path(&ini);
        let cards = cfg.wallpaper_families();
        assert_eq!(cards[0].active_path, raw);
        assert!(cards[0].contains_path(&full));
        assert_eq!(cfg.manual_next_pool(), std::slice::from_ref(&raw));
        cfg.video_path = full.clone(); // explicit manual switch
        assert_eq!(cfg.wallpaper_families()[0].active_path, full);
        cfg.select_playback_mode(Balanced);
        assert_eq!(cfg.video_path, raw);
        cfg.select_playback_mode(LowUsage);
        assert_eq!(cfg.video_path, full);
        cfg.select_playback_mode(Balanced);
        let balanced = cfg.playback_selection();
        assert!(cfg.finish_adaptive_job(&raw, std::slice::from_ref(&copy), &balanced));
        cfg.select_playback_mode(HighFidelity);
        cfg.select_playback_mode(Balanced);
        assert_eq!(cfg.video_path, full);

        fs::remove_file(copy).unwrap();
        assert_eq!(cfg.available_variant(full), Some(raw.clone()));
        assert_eq!(cfg.prune_missing_library(), 1);
        assert!(cfg.adaptive_choices.is_empty());
        fs::remove_file(source).unwrap();
        fs::remove_file(ini).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn removed_wallpaper_cannot_be_restored_by_an_adaptive_result() {
        let mut cfg = AppConfig { video_path: "wall.mp4".into(), ..Default::default() };
        cfg.add_to_library("wall.mp4");
        cfg.remember_adaptive_choice(PlaybackMode::Balanced, "wall.mp4");
        let initial = cfg.playback_selection();
        let mut disk = cfg.clone();
        let base = cfg.clone();
        cfg.remove_from_library("wall.mp4");
        cfg.merge_diff_onto(&base, &mut disk);
        assert!(!disk.finish_adaptive_job("wall.mp4", &["wall_orig.mp4".into()], &initial));
        assert!(disk.adaptive_choices.is_empty());
        assert!(disk.library.is_empty());
        assert!(disk.video_path.is_empty());
    }

    #[test]
    fn named_video_groups_preserve_exact_check_order_and_cascade_removal() {
        let mut cfg = AppConfig::default();
        cfg.add_to_library("a.mp4");
        cfg.add_to_library("b.mp4");
        cfg.add_to_library("c.mp4");

        // No active group initially -> auto pool is empty (single-wallpaper mode)
        assert!(cfg.active_playlist_pool().is_empty());

        // Create Group 1 and check videos in custom order: c -> a -> b
        let g1 = cfg.create_group("分组");
        assert_eq!(g1, "分组 1");
        assert_eq!(cfg.toggle_video_in_active_group("c.mp4"), Some(1));
        assert_eq!(cfg.toggle_video_in_active_group("a.mp4"), Some(2));
        assert_eq!(cfg.toggle_video_in_active_group("b.mp4"), Some(3));
        assert_eq!(cfg.active_group_video_order("c.mp4"), Some(1));
        assert_eq!(cfg.active_group_video_order("a.mp4"), Some(2));
        assert_eq!(cfg.active_group_video_order("b.mp4"), Some(3));
        assert_eq!(
            cfg.active_playlist_pool(),
            vec!["c.mp4".to_string(), "a.mp4".to_string(), "b.mp4".to_string()]
        );

        // Unchecking #2 ("a.mp4") shifts #3 ("b.mp4") to #2 while keeping exact relative order!
        assert_eq!(cfg.toggle_video_in_active_group("a.mp4"), None);
        assert_eq!(cfg.active_group_video_order("c.mp4"), Some(1));
        assert_eq!(cfg.active_group_video_order("b.mp4"), Some(2));

        // Creating Group 2 gets unique name & independent selection
        let g2 = cfg.create_group("分组");
        assert_eq!(g2, "分组 2");
        assert_eq!(cfg.toggle_video_in_active_group("b.mp4"), Some(1));
        assert_eq!(cfg.active_playlist_pool(), vec!["b.mp4".to_string()]);

        // Removing from library cascades across ALL groups
        cfg.remove_from_library("b.mp4");
        assert!(cfg.active_playlist_pool().is_empty());
        cfg.active_group = g1;
        assert_eq!(cfg.active_playlist_pool(), vec!["c.mp4".to_string()]);

        // Deleting active group returns cleanly to single-wallpaper mode
        cfg.delete_group("分组 1");
        assert!(cfg.active_group.is_empty());
        assert_eq!(cfg.groups.len(), 1);
    }

    #[test]
    fn sequential_scheduler_loops_curated_group_and_enters_from_outside() {
        let pool = vec!["v1.mp4".into(), "v2.mp4".into(), "v3.mp4".into()];
        let mut sched = PlaylistScheduler::with_seed(42);
        // Outside current video enters group at index 0
        assert_eq!(
            sched.pick_next(&pool, "other.mp4", PlaylistOrder::Sequential),
            Some("v1.mp4".into())
        );
        assert_eq!(
            sched.pick_next(&pool, "v1.mp4", PlaylistOrder::Sequential),
            Some("v2.mp4".into())
        );
        assert_eq!(
            sched.pick_next(&pool, "v2.mp4", PlaylistOrder::Sequential),
            Some("v3.mp4".into())
        );
        assert_eq!(
            sched.pick_next(&pool, "v3.mp4", PlaylistOrder::Sequential),
            Some("v1.mp4".into())
        );
    }

    #[test]
    fn random_shuffle_bag_never_repeats_adjacent_and_covers_entire_group() {
        let pool = vec![
            "v1.mp4".into(),
            "v2.mp4".into(),
            "v3.mp4".into(),
            "v4.mp4".into(),
        ];
        let mut sched = PlaylistScheduler::with_seed(0xCAFE_BABE_1234_5678);
        let mut cur = "v1.mp4".to_string();

        // First 3 picks from v1 must cover {v2, v3, v4} with zero duplicates
        let mut seen = HashSet::new();
        seen.insert(cur.clone());
        for _ in 0..3 {
            let next = sched
                .pick_next(&pool, &cur, PlaylistOrder::Random)
                .expect("must pick next");
            assert_ne!(next, cur, "must not repeat immediately");
            assert!(seen.insert(next.clone()), "must cover all unplayed items before reshuffle");
            cur = next;
        }
        assert_eq!(seen.len(), 4);

        // Over 40 subsequent picks across multiple cycles, never repeat the exact same video consecutively
        for _ in 0..40 {
            let next = sched
                .pick_next(&pool, &cur, PlaylistOrder::Random)
                .expect("must pick next");
            assert_ne!(next, cur, "shuffle must never repeat adjacent item");
            cur = next;
        }
    }

    #[test]
    fn ui_layout_roundtrips_grid_and_list_cleanly() {
        assert_eq!(UiLayout::default(), UiLayout::Grid);
        assert_eq!(UiLayout::from_str(UiLayout::Grid.as_str()), UiLayout::Grid);
        assert_eq!(UiLayout::from_str(UiLayout::List.as_str()), UiLayout::List);
        assert_eq!(UiLayout::from_str("LIST"), UiLayout::List);
        assert_eq!(UiLayout::from_str("unknown"), UiLayout::Grid);
    }

    #[test]
    fn star_prompt_triggers_after_one_hour_and_respects_snooze_and_dismiss() {
        let mut cfg = AppConfig::default();
        assert!(!cfg.should_show_star_prompt(0));
        assert!(!cfg.should_show_star_prompt(3599));
        assert!(cfg.should_show_star_prompt(3600));
        assert!(cfg.should_show_star_prompt(5400));

        // Snoozing at 3700s waits another full hour (7300s) before prompting again.
        cfg.snooze_star_prompt(3700);
        assert_eq!(cfg.usage_seconds, 3700);
        assert_eq!(cfg.star_prompt_next_secs, 7300);
        assert!(!cfg.should_show_star_prompt(3700));
        assert!(!cfg.should_show_star_prompt(7299));
        assert!(cfg.should_show_star_prompt(7300));

        // Dismissing permanently suppresses future prompts regardless of usage.
        cfg.star_prompt_dismissed = true;
        assert!(!cfg.should_show_star_prompt(999_999));
    }

    #[test]
    fn default_2k_wallpaper_asset_and_pe_trailer_roundtrip_and_strip() {
        use std::io::Read;
        // 1. Verify repository 2K MP4 asset exists on disk without `include_bytes!` bloating `.rdata`.
        let asset = Path::new("assets").join("default_sunset_waves_2k.mp4");
        let mut f = fs::File::open(&asset).expect("assets/default_sunset_waves_2k.mp4 must exist");
        let meta = f.metadata().unwrap();
        assert!(meta.len() > 1_000_000);
        let mut hdr = [0u8; 8];
        f.read_exact(&mut hdr).unwrap();
        assert_eq!(&hdr[4..8], b"ftyp");

        // 2. Verify pack -> inspect -> extract -> strip roundtrips byte-for-byte cleanly.
        let tmp_dir = std::env::temp_dir().join(format!("tinyflow_trailer_test_{}", std::process::id()));
        let _ = fs::create_dir_all(&tmp_dir);
        let fake_exe = tmp_dir.join("pure.exe");
        let fake_mp4 = tmp_dir.join("sample.mp4");
        let packed_exe = tmp_dir.join("packed.exe");
        let extracted_mp4 = tmp_dir.join("extracted.mp4");
        let stripped_exe = tmp_dir.join("stripped.exe");

        let mut exe_bytes = vec![0x90u8; 512];
        exe_bytes[0] = b'M';
        exe_bytes[1] = b'Z';
        let mut mp4_bytes = vec![0u8, 0, 0, 24, b'f', b't', b'y', b'p', b'i', b's', b'o', b'm'];
        mp4_bytes.extend_from_slice(&[0xAB; 200]);

        fs::write(&fake_exe, &exe_bytes).unwrap();
        fs::write(&fake_mp4, &mp4_bytes).unwrap();

        assert!(inspect_exe_trailer(&fake_exe).is_none());
        let packed_len = pack_exe_with_trailer(&fake_exe, &fake_mp4, &packed_exe).unwrap();
        assert_eq!(
            packed_len,
            (exe_bytes.len() + mp4_bytes.len()) as u64 + TRAILER_FOOTER_LEN
        );
        assert_eq!(
            inspect_exe_trailer(&packed_exe),
            Some((exe_bytes.len() as u64, mp4_bytes.len() as u64))
        );

        // Idempotent re-pack must not double-append trailer!
        let repacked_len = pack_exe_with_trailer(&packed_exe, &fake_mp4, &packed_exe).unwrap();
        assert_eq!(repacked_len, packed_len);

        extract_trailer_to_file(&packed_exe, &extracted_mp4).unwrap();
        assert_eq!(fs::read(&extracted_mp4).unwrap(), mp4_bytes);

        let stripped_len = copy_exe_stripped(&packed_exe, &stripped_exe).unwrap();
        assert_eq!(stripped_len, exe_bytes.len() as u64);
        assert_eq!(fs::read(&stripped_exe).unwrap(), exe_bytes);
        assert!(inspect_exe_trailer(&stripped_exe).is_none());

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn per_video_cover_offsets_are_independent_and_cleaned_on_removal() {
        let mut cfg = AppConfig::default();
        let a = r"D:\wall\cyberpunk.mp4";
        let b = r"D:\wall\anime.mp4";
        cfg.add_to_library(a);
        cfg.add_to_library(b);

        // Default is 50 (center) for every wallpaper
        assert_eq!(cfg.cover_offset_for(a), 50);
        assert_eq!(cfg.cover_offset_for(b), 50);

        // Setting A to 85 and B to 15 keeps them completely independent (case-insensitive)
        cfg.set_cover_offset_for(a, 85);
        cfg.set_cover_offset_for(b, 15);
        assert_eq!(cfg.cover_offset_for(r"d:\wall\CYBERPUNK.mp4"), 85);
        assert_eq!(cfg.cover_offset_for(b), 15);

        // Active offset follows whichever wallpaper is currently selected
        cfg.video_path = a.to_string();
        assert_eq!(cfg.active_cover_offset_x(), 85);
        cfg.video_path = b.to_string();
        assert_eq!(cfg.active_cover_offset_x(), 15);

        // Resetting back to 50 removes the stored entry; removing from library cleans up too
        cfg.set_cover_offset_for(a, 50);
        assert_eq!(cfg.cover_offset_for(a), 50);
        assert_eq!(cfg.video_cover_offsets.len(), 1);
        cfg.remove_from_library(b);
        assert!(cfg.video_cover_offsets.is_empty());

        // Same-family variants inherit Cover offset seamlessly without stale duplicates
        let raw = r"D:\wall\robin.mp4";
        let copy2k = r"D:\wall\robin_2k.mp4";
        cfg.set_cover_offset_for(copy2k, 100);
        assert_eq!(cfg.cover_offset_for(raw), 100);
        assert_eq!(cfg.cover_offset_for(copy2k), 100);
        cfg.set_cover_offset_for(raw, 72);
        assert_eq!(cfg.cover_offset_for(copy2k), 72);
        assert_eq!(cfg.video_cover_offsets.len(), 1);
        cfg.set_cover_offset_for(copy2k, 50);
        assert!(cfg.video_cover_offsets.is_empty());
    }

    #[test]
    fn startup_approved_byte_and_current_user_id_are_valid() {
        assert!(is_startup_approved_byte_enabled(0x02));
        assert!(is_startup_approved_byte_enabled(0x00));
        assert!(!is_startup_approved_byte_enabled(0x03));
        assert!(!is_startup_approved_byte_enabled(0x01));

        let uid = current_windows_user_id().expect("Windows USERNAME should be present");
        assert!(!uid.trim().is_empty());
    }

    #[test]
    fn atomic_config_save_creates_backup_and_recovers_from_corrupt_primary() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "tinyflow_cfg_atomic_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();
        let cfg_path = tmp_dir.join("config.ini");
        let bak_path = config_backup_path(&cfg_path);

        let mut cfg = AppConfig {
            video_path: r"D:\wall\sunset.mp4".to_string(),
            fps_cap: 60,
            dim_percent: 30,
            ..Default::default()
        };
        cfg.save_to_path(&cfg_path).unwrap();
        assert!(cfg_path.is_file());

        // Second save snapshots the previous valid config into `.bak`.
        cfg.fps_cap = 24;
        cfg.save_to_path(&cfg_path).unwrap();
        assert!(bak_path.is_file());

        // Corrupt primary with NUL bytes -> load must transparently recover from `.bak`.
        fs::write(&cfg_path, "\0\0\0\0").unwrap();
        let recovered = AppConfig::load_from_path(&cfg_path);
        assert_eq!(recovered.video_path, r"D:\wall\sunset.mp4");
        assert_eq!(recovered.fps_cap, 60);
        assert_eq!(recovered.dim_percent, 30);

        // Missing primary -> also recovers from `.bak`.
        fs::remove_file(&cfg_path).unwrap();
        let recovered2 = AppConfig::load_from_path(&cfg_path);
        assert_eq!(recovered2.video_path, r"D:\wall\sunset.mp4");

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn load_from_path_strips_utf8_bom_and_preserves_unicode_paths() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "tinyflow_cfg_bom_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();
        let cfg_path = tmp_dir.join("config.ini");

        let content = "\u{FEFF}language=zh\nui_theme=win11\nvideo_path=D:\\壁纸\\知更鸟_4K.mp4\nlibrary=D:\\壁纸\\知更鸟_4K.mp4\n";
        fs::write(&cfg_path, content.as_bytes()).unwrap();

        let loaded = AppConfig::load_from_path(&cfg_path);
        assert_eq!(loaded.language, LanguageSetting::Zh);
        assert_eq!(loaded.ui_theme, UiThemeStyle::Win11);
        assert_eq!(loaded.video_path, r"D:\壁纸\知更鸟_4K.mp4");
        assert_eq!(loaded.library, vec![r"D:\壁纸\知更鸟_4K.mp4".to_string()]);

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn custom_theme_config_roundtrips_and_parses_hex_cleanly() {
        assert_eq!(parse_hex_rgb("#8ab4f8"), Some(0x8AB4F8));
        assert_eq!(parse_hex_rgb("  1967D2 "), Some(0x1967D2));
        assert_eq!(parse_hex_rgb("#abc"), Some(0xAABBCC));
        assert_eq!(parse_hex_rgb("#ZZZZZZ"), None);
        assert_eq!(parse_hex_rgb("12345"), None);
        assert_eq!(format_hex_rgb(0x00090A), "#00090A");

        let tmp_dir = std::env::temp_dir().join(format!(
            "tinyflow_cfg_custom_theme_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();
        let cfg_path = tmp_dir.join("config.ini");

        let cfg = AppConfig {
            ui_theme: UiThemeStyle::Custom,
            custom_theme: CustomThemeSpec {
                accent_rgb: 0x10B981,
                surface_rgb: 0x0F172A,
                mode: CustomThemeMode::Dark,
            },
            ..Default::default()
        };
        cfg.save_to_path(&cfg_path).unwrap();

        let loaded = AppConfig::load_from_path(&cfg_path);
        assert_eq!(loaded.ui_theme, UiThemeStyle::Custom);
        assert_eq!(loaded.custom_theme, cfg.custom_theme);

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn concurrent_ui_and_daemon_saves_merge_without_clobbering_fields() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "tinyflow_cfg_merge_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();
        let cfg_path = tmp_dir.join("config.ini");

        // Initial persisted state
        let mut initial = AppConfig {
            video_path: r"D:\wall\a.mp4".to_string(),
            dim_percent: 0,
            usage_seconds: 100,
            ..Default::default()
        };
        initial.add_to_library(r"D:\wall\a.mp4");
        initial.add_to_library(r"D:\wall\b.mp4");
        initial.save_to_path(&cfg_path).unwrap();

        // UI opens and snapshots `base`
        let mut ui_cfg = AppConfig::load_from_path(&cfg_path);
        let mut ui_base = ui_cfg.clone();

        // While Settings is open, daemon rotates to b.mp4, toggles pause, and adds +120s usage
        let daemon_after = AppConfig::update_on_disk_at(&cfg_path, |disk| {
            disk.video_path = r"D:\wall\b.mp4".to_string();
            disk.manual_paused = true;
            disk.usage_seconds = disk.usage_seconds.max(220);
        })
        .unwrap();
        assert_eq!(daemon_after.config_rev, 1);

        // User edits dim_percent in UI (still holding stale video_path=a.mp4) and saves diff
        ui_cfg.dim_percent = 30;
        ui_cfg.save_diff_from_at(&cfg_path, &mut ui_base).unwrap();

        // Disk MUST keep BOTH daemon's rotation/pause/usage AND UI's dim_percent!
        let final_cfg = AppConfig::load_from_path(&cfg_path);
        assert_eq!(final_cfg.video_path, r"D:\wall\b.mp4");
        assert!(final_cfg.manual_paused);
        assert_eq!(final_cfg.usage_seconds, 220);
        assert_eq!(final_cfg.dim_percent, 30);
        assert_eq!(final_cfg.config_rev, 2);
        // UI state and base are now synced to the merged result
        assert_eq!(ui_cfg.video_path, r"D:\wall\b.mp4");
        assert_eq!(ui_base.dim_percent, 30);

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn library_family_cap_preserves_derived_variants_beyond_64_raw_entries() {
        let mut cfg = AppConfig::default();
        for i in 0..80 {
            cfg.add_to_library(&format!(r"D:\wall\clip_{i}.mp4"));
            cfg.add_to_library(&format!(r"D:\wall\clip_{i}_2k.mp4"));
        }
        // 80 families * 2 entries = 160 raw entries, all kept without silent truncation at 64!
        assert_eq!(cfg.library.len(), 160);
    }
}
