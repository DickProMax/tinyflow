mod adaptive;
pub mod encoder;
pub mod family;
pub mod mp4_probe;
pub mod plan;
mod quality;

pub use adaptive::optimize_adaptive;
pub use encoder::transcode_to_mp4_with_options;
pub use family::{
    classify_copy_variant, existing_copy_for_preset, fold_library_families, format_copy_meta,
    lower_compression_presets, preferred_sibling, reorder_library_family, wallpaper_family_key, CopyVariantKind,
    WallpaperFamily,
};
pub use mp4_probe::{import_videos, VideoInfo};
pub use plan::{
    TranscodeCropSpec, TranscodeOptions, TranscodeProgress,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use crate::config::{ImportResolution, PlaybackMode};
    use crate::player::decoder::FrameRate;
    use super::family::{compute_output_path, is_compressed_copy_path, strip_resolution_suffix};
    use super::mp4_probe::parse_mp4_tkhd_dimensions;
    use super::plan::{
        choose_encoder_dpb_profile, choose_transcode_fps, compute_original_matched_bitrate,
        compute_target_size_for_preset, compute_transcode_crop_rect, resolve_downward_bitrate,
        should_suggest_compression, transcode_timestamp,
    };

    #[test]
    fn preserves_portrait_resolution_without_landscape_crush() {
        let (w, h, _) = compute_target_size_for_preset(1080, 1920, ImportResolution::P1080);
        assert_eq!((w, h), (1080, 1920));
        let (w2, h2, _) = compute_target_size_for_preset(2160, 3840, ImportResolution::P1080);
        assert_eq!((w2, h2), (1080, 1920));
    }

    #[test]
    fn compresses_4k_accurately_across_all_resolution_presets() {
        assert_eq!(
            compute_target_size_for_preset(3840, 2160, ImportResolution::P720),
            (1280, 720, 5_500_000)
        );
        assert_eq!(
            compute_target_size_for_preset(3840, 2160, ImportResolution::P1080),
            (1920, 1080, 11_000_000)
        );
        assert_eq!(
            compute_target_size_for_preset(3840, 2160, ImportResolution::P1440),
            (2560, 1440, 20_000_000)
        );
        assert_eq!(
            compute_target_size_for_preset(3840, 2160, ImportResolution::Original),
            (3840, 2160, 36_000_000)
        );
        assert_eq!(choose_encoder_dpb_profile(2560, 1440, false), (3, 2));
        assert_eq!(choose_encoder_dpb_profile(1920, 1080, false), (3, 2));
        assert_eq!(choose_encoder_dpb_profile(3840, 2160, false), (2, 1));

        assert_eq!(choose_encoder_dpb_profile(2560, 1440, true), (1, 0));

        // High-bitrate 4K 50 Mbps source (62.5 MB over 10s) receives 1.25x (62.5 Mbps) headroom
        // during HQ B-frame + multi-ref remastering so fine textures never smear!
        let matched = compute_original_matched_bitrate(
            3840,
            2160,
            62_500_000,
            Some(100_000_000),
            36_000_000,
        );
        assert_eq!(matched, 62_500_000);

        // Lightweight 2K ~3.2 Mbps source (12 MB over 30s) stays compact at the gentle 6 Mbps
        // floor instead of inflating 7x to 22 Mbps!
        let light_2k = compute_original_matched_bitrate(
            2560,
            1440,
            12_000_000,
            Some(300_000_000),
            20_000_000,
        );
        assert_eq!(light_2k, 6_000_000);
    }

    #[test]
    fn strips_previous_resolution_tag_without_stacking() {
        assert_eq!(strip_resolution_suffix("scene_1080p"), "scene");
        assert_eq!(strip_resolution_suffix("scene_2k"), "scene");
        assert_eq!(strip_resolution_suffix("scene_720p"), "scene");
        assert_eq!(strip_resolution_suffix("scene_orig"), "scene");
        assert_eq!(strip_resolution_suffix("scene_eco"), "scene");
        assert_eq!(strip_resolution_suffix("scene"), "scene");
    }

    #[test]
    fn oversize_prompt_only_triggers_when_compression_has_real_benefit() {
        use ImportResolution::{P1080, P1440};
        use PlaybackMode::{Balanced, HighFidelity, LowUsage};
        let mib = 1024 * 1024;
        for (w, h) in [(1920, 1080), (2560, 1440), (1440, 2560)] {
            assert!(!should_suggest_compression(w, h, 220 * mib, P1440, Balanced));
        }
        assert!(!should_suggest_compression(1920, 1080, 220 * mib, P1080, LowUsage));
        assert!(should_suggest_compression(2160, 3840, 40 * mib, P1080, LowUsage));
        assert!(!should_suggest_compression(3840, 2160, 40 * mib, P1440, Balanced));
        assert!(should_suggest_compression(3840, 2160, 95 * mib, P1440, Balanced));
        assert!(should_suggest_compression(5160, 2160, 50 * mib, P1440, Balanced));
        assert!(!should_suggest_compression(5160, 2160, 250 * mib, P1440, HighFidelity));
    }

    #[test]
    fn direct_sources_and_their_copies_keep_distinct_families() {
        let source = Path::new(r"D:\app\scene_2k.MKV");
        let remaster = family::compute_copy_path(source, ImportResolution::Original);
        let smaller = family::compute_copy_path(source, ImportResolution::P720);
        assert_eq!(remaster, PathBuf::from(r"D:\app\scene_2k.MKV_orig.mp4"));
        assert_eq!(smaller, PathBuf::from(r"D:\app\scene_2k.MKV_720p.mp4"));
        assert_eq!(classify_copy_variant(source), CopyVariantKind::Source);
        assert_eq!(classify_copy_variant(&remaster), CopyVariantKind::OrigLowVram);
        let key = wallpaper_family_key(source);
        assert_eq!(key, wallpaper_family_key(&remaster));
        assert_eq!(key, wallpaper_family_key(&smaller));
        assert_ne!(key, wallpaper_family_key(Path::new(r"D:\app\scene_2k.mp4")));
        assert_ne!(key, wallpaper_family_key(Path::new(r"D:\app\scene_2k.mov")));
    }

    #[test]
    fn saves_converted_and_compressed_copies_next_to_source_with_single_copy_per_resolution() {
        // Non-MP4 imported at Original resolution produces clean `<name>.mp4` next to source
        assert_eq!(
            compute_output_path(Path::new(r"D:\app\scene.mov"), ImportResolution::Original),
            PathBuf::from(r"D:\app\scene.mp4")
        );
        // Each lower resolution maps to strictly ONE canonical path (no `_copy` duplicates!)
        assert_eq!(
            compute_output_path(Path::new(r"D:\app\scene.mp4"), ImportResolution::P1440),
            PathBuf::from(r"D:\app\scene_2k.mp4")
        );
        assert_eq!(
            compute_output_path(Path::new(r"D:\app\scene_4k.mp4"), ImportResolution::P1080),
            PathBuf::from(r"D:\app\scene_4k_1080p.mp4")
        );
        // Requesting 2K again on `scene_2k.mp4` resolves to the exact same path -> blocked as existing!
        assert_eq!(
            compute_output_path(Path::new(r"D:\app\scene_2k.mp4"), ImportResolution::P1440),
            PathBuf::from(r"D:\app\scene_2k.mp4")
        );
        assert_eq!(
            existing_copy_for_preset(Path::new(r"D:\app\scene_2k.mp4"), ImportResolution::P1440),
            Some(PathBuf::from(r"D:\app\scene_2k.mp4"))
        );
    }

    #[test]
    fn transcode_progress_tracks_single_and_batch_fractions_monotonically() {
        let p = TranscodeProgress::new(2);
        assert_eq!(p.fraction(), 0.0);
        p.set_file_progress(0, 0.5);
        assert!((p.fraction() - 0.25).abs() < 0.001);
        p.set_file_progress(0, 1.0);
        assert!((p.fraction() - 0.5).abs() < 0.001);
        p.set_file_progress(1, 0.5);
        assert!((p.fraction() - 0.75).abs() < 0.001);
        p.set_file_progress(1, 1.0);
        assert!((p.fraction() - 1.0).abs() < 0.001);
    }

    #[test]
    fn detects_compressed_copy_paths_and_formats_hover_meta() {
        // TinyFlow-generated copies (including `_orig` low-VRAM remasters and lower-res copies) ARE copies
        assert!(is_compressed_copy_path(Path::new(r"D:\app\scene_orig.mp4")));
        assert!(is_compressed_copy_path(Path::new(
            r"C:\Users\1\AppData\Local\TinyFlow\optimized\scene_orig.mp4"
        )));
        assert!(is_compressed_copy_path(Path::new(r"D:\app\scene_2k.mp4")));
        assert!(is_compressed_copy_path(Path::new(r"D:\app\scene_1080p.mp4")));
        assert!(is_compressed_copy_path(Path::new(r"D:\app\scene_720p.mp4")));
        assert!(is_compressed_copy_path(Path::new(r"D:\app\scene_2k_copy.mp4")));
        assert!(is_compressed_copy_path(Path::new(
            r"C:\Users\1\AppData\Local\TinyFlow\optimized\foo_eco.mp4"
        )));
        // Built-in default 2K wallpaper and plain original MP4s are NOT copies
        assert!(!is_compressed_copy_path(Path::new(
            r"C:\Users\1\AppData\Local\TinyFlow\TinyFlow_Sunset_Waves_2K.mp4"
        )));
        assert!(!is_compressed_copy_path(Path::new(r"D:\app\original_wallpaper.mp4")));

        // Strictly lower compression options
        assert_eq!(
            lower_compression_presets(3840, 2160),
            vec![ImportResolution::P1440, ImportResolution::P1080, ImportResolution::P720]
        );
        assert_eq!(
            lower_compression_presets(2560, 1440),
            vec![ImportResolution::P1080, ImportResolution::P720]
        );
        assert_eq!(
            lower_compression_presets(1920, 1080),
            vec![ImportResolution::P720]
        );
        assert!(lower_compression_presets(1280, 720).is_empty());

        assert_eq!(
            format_copy_meta(2560, 1086, 9_221_186),
            "2560×1086 · 8.8 MB"
        );
        assert_eq!(format_copy_meta(1280, 720, 512 * 1024), "1280×720 · 512 KB");
    }

    #[test]
    fn parses_mp4_tkhd_dimensions_without_com_or_media_foundation() {
        // Synthetic MP4 v0 tkhd box: 4 bytes "tkhd" + 76 bytes fields + 16.16 fixed W/H
        let mut buf = vec![0u8; 96];
        buf[4..8].copy_from_slice(b"tkhd");
        buf[8] = 0; // version 0
        let w: u32 = 2560 << 16;
        let h: u32 = 1086 << 16;
        buf[84..88].copy_from_slice(&w.to_be_bytes());
        buf[88..92].copy_from_slice(&h.to_be_bytes());
        assert_eq!(parse_mp4_tkhd_dimensions(&buf), Some((2560, 1086)));
    }

    #[test]
    fn inactive_cards_follow_mode_but_explicit_video_wins() {
        let lib = ["s.mp4", "s_2K.mp4", "s_1080p.mp4", "s_720p.mp4"].map(String::from);
        for (mode, expected) in [
            (PlaybackMode::LowUsage, "s_1080p.mp4"),
            (PlaybackMode::Balanced, "s_2K.mp4"),
            (PlaybackMode::HighFidelity, "s.mp4"),
        ] {
            let cards = fold_library_families(&lib, "", mode);
            assert_eq!(cards.len(), 1);
            assert_eq!(cards[0].active_path, expected);
            let active = fold_library_families(&lib, "s_720p.mp4", mode);
            assert_eq!(active[0].active_path, "s_720p.mp4");
        }
        let small_copy = ["s.mp4".into(), "s_720p.mp4".into()];
        let cards = fold_library_families(&small_copy, "", PlaybackMode::Balanced);
        assert_eq!(cards[0].active_path, "s.mp4");
    }

    #[test]
    fn folds_source_and_derived_copies_into_single_family_and_protects_last_playable() {
        let lib = vec![
            r"D:\wall\cyber.mp4".to_string(),
            r"D:\wall\cyber_1080p.mp4".to_string(),
            r"D:\wall\ocean.mp4".to_string(),
            r"D:\wall\cyber_orig.mp4".to_string(),
            r"D:\wall\solo_720p.mp4".to_string(),
            r"D:\wall\solo_1080p.mp4".to_string(),
        ];

        let families = fold_library_families(&lib, r"D:\wall\cyber_1080p.mp4", PlaybackMode::Balanced);
        assert_eq!(families.len(), 3);

        // Family 0: cyber source + _orig + _1080p folded into 1 card
        let f0 = &families[0];
        assert_eq!(f0.display_path, r"D:\wall\cyber.mp4");
        assert_eq!(f0.active_path, r"D:\wall\cyber_1080p.mp4");
        assert_eq!(f0.active_kind, CopyVariantKind::P1080);
        assert!(f0.is_active);
        assert_eq!(f0.derived_count(), 2);
        assert_eq!(f0.cleanable_derived_copies().len(), 2);

        // Family 2: no source file, only 1080p + 720p -> cleanable must keep 1080p alive!
        let f2 = &families[2];
        assert!(f2.source_path.is_none());
        assert_eq!(f2.display_path, r"D:\wall\solo_1080p.mp4");
        assert_eq!(
            f2.cleanable_derived_copies(),
            vec![r"D:\wall\solo_720p.mp4".to_string()]
        );

        // Reorder family 2 ("solo") before family 0 ("cyber") -> moves all solo variants together
        let mut reordered = lib.clone();
        assert!(reorder_library_family(&mut reordered, &families, 2, 0));
        let after = fold_library_families(&reordered, "", PlaybackMode::Balanced);
        assert_eq!(after[0].display_path, r"D:\wall\solo_1080p.mp4");
        assert_eq!(after[1].display_path, r"D:\wall\cyber.mp4");
        // Inactive family prefers its highest-tier derived copy (`_orig`) over heavy raw source
        assert_eq!(after[1].active_path, r"D:\wall\cyber_orig.mp4");
        assert_eq!(after[1].active_kind, CopyVariantKind::OrigLowVram);
        assert_eq!(after[2].display_path, r"D:\wall\ocean.mp4");
        assert_eq!(after[2].active_path, r"D:\wall\ocean.mp4");

        // Family with raw 5K source + `_2k` copy defaults inactive clicks to `_2k`
        let pair = vec![
            r"D:\app\robin.mp4".to_string(),
            r"D:\app\robin_2k.mp4".to_string(),
        ];
        let pair_fam = fold_library_families(&pair, "", PlaybackMode::Balanced);
        assert_eq!(pair_fam.len(), 1);
        assert_eq!(pair_fam[0].display_path, r"D:\app\robin.mp4");
        assert_eq!(pair_fam[0].active_path, r"D:\app\robin_2k.mp4");
        assert_eq!(pair_fam[0].active_kind, CopyVariantKind::P1440);
    }

    #[test]
    fn transcode_fps_and_sampling_preserve_exact_duration_without_slowmo_drift() {
        for (src, preset, dst) in [
            (120, ImportResolution::P1440, 60),
            (120, ImportResolution::P720, 30),
            (144, ImportResolution::P1080, 60),
            (50, ImportResolution::P720, 25),
            (60, ImportResolution::P1080, 60),
            (30, ImportResolution::P1440, 30),
            (24, ImportResolution::P1440, 24),
        ] {
            let source = FrameRate::new(src, 1);
            let target = choose_transcode_fps(source, preset);
            assert_eq!(target.fps(), f64::from(dst));
            let mut timestamps: Vec<_> = (0..20 * i64::from(src))
                .map(|i| transcode_timestamp(i * 10_000_000 / i64::from(src), source, target))
                .collect();
            timestamps.dedup();
            assert_eq!(timestamps.len(), 20 * dst as usize);
            for (i, &ts) in timestamps.iter().enumerate() {
                assert_eq!(ts, i as i64 * 10_000_000 / i64::from(dst));
            }
        }
    }

    #[test]
    fn transcode_preserves_fractional_rates_and_variable_timestamps() {
        for (num, den) in [(25, 1), (48, 1), (50, 1), (24000, 1001), (30000, 1001), (60000, 1001)] {
            let rate = FrameRate::new(num, den);
            for preset in [ImportResolution::Original, ImportResolution::P1080, ImportResolution::P1440] {
                let target = choose_transcode_fps(rate, preset);
                assert_eq!(target, rate);
                for ts in [0, 160_000, 910_000, 36_000_000_000] {
                    assert_eq!(transcode_timestamp(ts, rate, target), ts);
                }
            }
        }
        let source = FrameRate::new(60000, 1001);
        let target = choose_transcode_fps(source, ImportResolution::P720);
        assert_eq!(target.fps(), 30000.0 / 1001.0);
        assert_eq!(transcode_timestamp(10_010_000, source, target), 10_010_000);
    }

    #[test]
    fn missing_or_reset_timestamps_keep_all_source_frames() {
        let mut timeline = plan::SourceTimeline::default();
        let positions = [42, 42, 42, 0, 200_000, 600_000].map(|ts| timeline.advance(ts, 200_000));
        assert_eq!(positions, [0, 200_000, 400_000, 600_000, 800_000, 1_200_000]);
        assert_eq!(timeline.end, 1_400_000);
    }

    #[test]
    fn viewport_crop_discards_offscreen_pixels_and_restores_hw_4k_decode() {
        // Real-world 5K ultrawide (5160x2160) on 16:10 display (3200x2000) with Cover X=18%
        let (cx, cy, cw, ch) = compute_transcode_crop_rect(
            5160,
            2160,
            TranscodeCropSpec {
                monitor_w: 3200,
                monitor_h: 2000,
                cover_offset_x: 18,
                cover_offset_y: 50,
            },
        );
        assert_eq!((cx, cy, cw, ch), (306, 0, 3456, 2160));
        assert_eq!(cx % 2, 0);
        assert_eq!(cw % 2, 0);
        // After viewport cropping, even full Original 2160p fits strictly inside H.264 4K HW decode (<=4096)!
        let (orig_w, orig_h, _) = compute_target_size_for_preset(cw, ch, ImportResolution::Original);
        assert_eq!((orig_w, orig_h), (3456, 2160));
        // And 2K preset keeps full 1440p vertical crispness instead of collapsing to 2560x1072!
        let (p2k_w, p2k_h, _) = compute_target_size_for_preset(cw, ch, ImportResolution::P1440);
        assert_eq!((p2k_w, p2k_h), (2304, 1440));

        // Far-left (0%) and far-right (100%) align strictly with frame edges
        let (lx, _, lw, _) = compute_transcode_crop_rect(
            5160,
            2160,
            TranscodeCropSpec {
                monitor_w: 3200,
                monitor_h: 2000,
                cover_offset_x: 0,
                cover_offset_y: 50,
            },
        );
        assert_eq!((lx, lw), (0, 3456));
        let (rx, _, rw, _) = compute_transcode_crop_rect(
            5160,
            2160,
            TranscodeCropSpec {
                monitor_w: 3200,
                monitor_h: 2000,
                cover_offset_x: 100,
                cover_offset_y: 50,
            },
        );
        assert_eq!((rx, rw), (1704, 3456));
        assert_eq!(rx + rw, 5160);

        // Tall video on 16:9 display crops vertically centered
        let (vx, vy, vw, vh) = compute_transcode_crop_rect(
            2160,
            3840,
            TranscodeCropSpec {
                monitor_w: 1920,
                monitor_h: 1080,
                cover_offset_x: 50,
                cover_offset_y: 50,
            },
        );
        assert_eq!(vx, 0);
        assert_eq!(vw, 2160);
        assert_eq!(vh, 1214);
        assert_eq!(vy % 2, 0);
        assert!(vy + vh <= 3840);

        // Aspect ratio already matching display (within 1.5%) leaves full frame untouched
        assert_eq!(
            compute_transcode_crop_rect(
                3840,
                2160,
                TranscodeCropSpec {
                    monitor_w: 1920,
                    monitor_h: 1080,
                    cover_offset_x: 20,
                    cover_offset_y: 50,
                },
            ),
            (0, 0, 3840, 2160)
        );
    }

    #[test]
    fn downward_only_bitrate_scales_dynamically_by_source_percentage_without_bloat() {
        let dur_20s = Some(200_000_000i64); // 20 seconds

        // 1. Lightweight 6 Mbps source (15 MB / 20s):
        //    - Auto (0) clamps strictly below 90% (= 5.4 Mbps), never bloating to 28 Mbps!
        //    - 75% targets exact 4.5 Mbps; 50% targets exact 3.0 Mbps; 30% targets exact 1.8 Mbps.
        let bytes_6mbps = 15_000_000u64;
        let (auto_mean, auto_max, _) = resolve_downward_bitrate(
            ImportResolution::P1440,
            2560,
            1440,
            60,
            20_000_000,
            0,
            bytes_6mbps,
            dur_20s,
            1.0,
        );
        assert_eq!(auto_mean, 5_400_000);
        assert!(auto_max <= 6_500_000);

        let (pct75_mean, _, _) = resolve_downward_bitrate(
            ImportResolution::Original,
            3840,
            2160,
            60,
            36_000_000,
            75,
            bytes_6mbps,
            dur_20s,
            1.0,
        );
        assert_eq!(pct75_mean, 4_500_000);

        let (pct50_mean, _, _) = resolve_downward_bitrate(
            ImportResolution::P1440,
            2560,
            1440,
            60,
            20_000_000,
            50,
            bytes_6mbps,
            dur_20s,
            1.0,
        );
        assert_eq!(pct50_mean, 3_000_000);

        let (pct30_mean, _, _) = resolve_downward_bitrate(
            ImportResolution::P1080,
            1920,
            1080,
            60,
            11_000_000,
            30,
            bytes_6mbps,
            dur_20s,
            1.0,
        );
        assert_eq!(pct30_mean, 1_800_000);

        // 2. Heavy 40 Mbps source (100 MB / 20s): 50% -> 20 Mbps; with 67% crop -> 13.4 Mbps!
        let bytes_40mbps = 100_000_000u64;
        let (p50_full, _, _) = resolve_downward_bitrate(
            ImportResolution::P1440,
            2560,
            1440,
            60,
            20_000_000,
            50,
            bytes_40mbps,
            dur_20s,
            1.0,
        );
        assert_eq!(p50_full, 20_000_000);

        let (p50_crop, _, _) = resolve_downward_bitrate(
            ImportResolution::P1440,
            2304,
            1440,
            60,
            20_000_000,
            50,
            bytes_40mbps,
            dur_20s,
            0.67,
        );
        assert_eq!(p50_crop, 13_400_000);

        // 3. Monstrous 294 Mbps 5K source with 90% caps cleanly at H.264 encoder max (120 Mbps)
        let bytes_heavy = 2_308_431_978u64;
        let dur_62s = Some(627_000_000i64);
        let (p90_heavy, _, _) = resolve_downward_bitrate(
            ImportResolution::Original,
            3456,
            2160,
            60,
            36_000_000,
            90,
            bytes_heavy,
            dur_62s,
            1.0,
        );
        assert_eq!(p90_heavy, 120_000_000);
    }
}
