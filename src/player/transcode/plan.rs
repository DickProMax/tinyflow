use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use crate::config::{AppConfig, ImportResolution, PlaybackMode, ScaleMode};
use crate::player::decoder::FrameRate;

/// H.264 Level 5.2 practical maximum frame dimensions (`4096x2304`).
pub(super) const H264_MAX_LONG: u32 = 4096;
pub(super) const H264_MAX_SHORT: u32 = 2304;

pub fn should_suggest_compression(
    w: u32,
    h: u32,
    size_bytes: u64,
    preset: ImportResolution,
    mode: PlaybackMode,
) -> bool {
    let Some((cap_long, cap_short)) = preset.caps() else {
        return false;
    };
    let long = w.max(h);
    let short = w.min(h);
    // A long recording can be large while having low per-frame costs.
    if long <= cap_long && short <= cap_short {
        return false;
    }
    match mode {
        PlaybackMode::LowUsage => true,
        PlaybackMode::Balanced => {
            long > H264_MAX_LONG || short > H264_MAX_SHORT || size_bytes >= 80 * 1024 * 1024
        }
        PlaybackMode::HighFidelity => false,
    }
}

/// Lock-free real-time transcode progress shared between the background GPU encoder thread
/// and the Direct2D Ukiyo-e flowing-water progress bar UI.
pub struct TranscodeProgress {
    /// Overall progress in basis points (`0..=10000` => `0.00%..=100.00%`).
    pub permille: AtomicU32,
    /// Current 1-based file index in a batch.
    pub file_idx: AtomicU32,
    /// Total files in this batch.
    pub file_total: AtomicU32,
}

impl TranscodeProgress {
    pub fn new(file_total: u32) -> Arc<Self> {
        Arc::new(Self {
            permille: AtomicU32::new(0),
            file_idx: AtomicU32::new(1),
            file_total: AtomicU32::new(file_total.max(1)),
        })
    }

    pub fn fraction(&self) -> f32 {
        (self.permille.load(Ordering::Relaxed).min(10_000) as f32) / 10_000.0
    }

    pub fn set_file_progress(&self, zero_based_idx: u32, file_frac: f64) {
        let total = self.file_total.load(Ordering::Relaxed).max(1) as f64;
        let clamped = file_frac.clamp(0.0, 1.0);
        let overall = ((zero_based_idx as f64 + clamped) / total).clamp(0.0, 1.0);
        self.file_idx.store(zero_based_idx + 1, Ordering::Relaxed);
        self.permille
            .store((overall * 10_000.0).round() as u32, Ordering::Relaxed);
    }
}

/// Optional Cover-mode viewport framing passed into offline MP4 transcoding so off-screen
/// pixels outside the user's visible monitor crop are discarded before scaling & encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TranscodeCropSpec {
    pub monitor_w: u32,
    pub monitor_h: u32,
    /// Horizontal Cover framing offset (`0..=100`, `50` = centered) matching `AppConfig::cover_offset_for`.
    pub cover_offset_x: u8,
    /// Vertical Cover framing offset (`0..=100`, `50` = centered) matching `AppConfig::cover_offset_y_for`.
    pub cover_offset_y: u8,
}

/// Computes the even-aligned NV12 source crop rectangle `(crop_x, crop_y, crop_w, crop_h)` inside
/// a `(src_w, src_h)` video matching `ScaleMode::Cover` with `(cover_offset_x, cover_offset_y)` on `(monitor_w, monitor_h)`.
///
/// Discards off-screen pixels while guaranteeing even offsets & dimensions for 4:2:0 NV12 chroma.
/// If source and monitor aspect ratios already match within 1.5%, returns the full frame uncropped.
pub fn compute_transcode_crop_rect(
    src_w: u32,
    src_h: u32,
    spec: TranscodeCropSpec,
) -> (u32, u32, u32, u32) {
    let sw = (src_w & !1).max(2);
    let sh = (src_h & !1).max(2);
    if spec.monitor_w < 2 || spec.monitor_h < 2 {
        return (0, 0, sw, sh);
    }
    let src_ar = sw as f64 / sh as f64;
    let dst_ar = spec.monitor_w as f64 / spec.monitor_h as f64;
    if ((src_ar - dst_ar) / dst_ar).abs() <= 0.015 {
        return (0, 0, sw, sh);
    }
    if src_ar > dst_ar {
        let crop_w = (((sh as f64 * dst_ar).round() as u32) & !1).clamp(2, sw);
        let extra_w = sw.saturating_sub(crop_w);
        let frac = (spec.cover_offset_x.min(100) as f64) / 100.0;
        let crop_x = (((extra_w as f64 * frac).round() as u32) & !1).min(extra_w);
        (crop_x, 0, crop_w, sh)
    } else {
        let crop_h = (((sw as f64 / dst_ar).round() as u32) & !1).clamp(2, sh);
        let extra_h = sh.saturating_sub(crop_h);
        let frac = (spec.cover_offset_y.min(100) as f64) / 100.0;
        let crop_y = (((extra_h as f64 * frac).round() as u32) & !1).min(extra_h);
        (0, crop_y, sw, crop_h)
    }
}

/// User-configurable offline MP4 transcoding options.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TranscodeOptions {
    /// Optional Cover-mode viewport crop (only enabled when user opts into `transcode_crop_to_cover`).
    pub crop: Option<TranscodeCropSpec>,
    /// Optional downward-only bitrate percentage relative to the source video (`0` = Auto,
    /// `10..=95` = percentage of source bitrate so compressed copies stay strictly smaller).
    pub bitrate_percent: u8,
}

impl TranscodeOptions {
    /// Use the same explicit bitrate and crop settings for Settings and tray imports.
    pub fn for_batch(
        cfg: &AppConfig,
        paths: Vec<String>,
        display: Option<(u32, u32)>,
    ) -> Vec<(String, Self)> {
        let cover = if cfg.transcode_crop_to_cover && cfg.scale_mode == ScaleMode::Cover {
            display.or_else(|| {
                crate::desktop::primary_monitor()
                    .map(|m| (m.width().max(2) as u32, m.height().max(2) as u32))
            })
        } else {
            None
        };
        paths
            .into_iter()
            .map(|path| {
                let crop = cover.map(|(monitor_w, monitor_h)| TranscodeCropSpec {
                    monitor_w,
                    monitor_h,
                    cover_offset_x: cfg.cover_offset_for(&path),
                    cover_offset_y: cfg.cover_offset_y_for(&path),
                });
                let options = Self {
                    crop,
                    bitrate_percent: cfg.transcode_bitrate_percent,
                };
                (path, options)
            })
            .collect()
    }
}

/// Computes orientation-aware, even-aligned H.264 target dimensions & bitrate for an `ImportResolution`.
pub fn compute_target_size_for_preset(
    src_w: u32,
    src_h: u32,
    preset: ImportResolution,
) -> (u32, u32, u32) {
    let (cap_long, cap_short) = preset.caps().unwrap_or((H264_MAX_LONG, H264_MAX_SHORT));
    let (max_w, max_h) = if src_h > src_w {
        (cap_short.max(2), cap_long.max(2))
    } else {
        (cap_long.max(2), cap_short.max(2))
    };
    let scale = (max_w as f64 / src_w.max(2) as f64)
        .min(max_h as f64 / src_h.max(2) as f64)
        .min(1.0);
    let dst_w = (((src_w as f64 * scale).round() as u32) & !1).max(2);
    let dst_h = (((src_h as f64 * scale).round() as u32) & !1).max(2);

    let long = dst_w.max(dst_h);
    let bitrate = if long >= 3200 {
        36_000_000
    } else if long > 2000 {
        20_000_000
    } else if long >= 1600 {
        11_000_000
    } else {
        5_500_000
    };
    (dst_w, dst_h, bitrate)
}

/// Only the explicit low-VRAM remaster minimizes decoded picture buffering.
/// Keep temporal prediction available for ordinary imports and smaller copies.
pub fn choose_encoder_dpb_profile(dst_w: u32, dst_h: u32, low_vram: bool) -> (u32, u32) {
    if low_vram {
        (1, 0)
    } else if dst_w.max(dst_h) > 2800 {
        (2, 1)
    } else {
        (3, 2)
    }
}

pub fn choose_transcode_fps(source: FrameRate, preset: ImportResolution) -> FrameRate {
    let limit = if preset == ImportResolution::P720 { 30 } else { 60 };
    let fps = source.fps();
    if fps <= f64::from(limit) {
        return source;
    }

    // Prefer even cadence for 50 -> 25, 59.94 -> 29.97 and 120 -> 60.
    let half = fps / 2.0;
    if (0.8 * f64::from(limit)..=f64::from(limit)).contains(&half) {
        return FrameRate::new(source.numerator, source.denominator * 2);
    }
    FrameRate::new(limit, 1)
}

/// Preserve positive presentation deltas. Some readers restart their clock
/// midstream or report identical PTS for every sample. Re-anchor at the end
/// of the preceding sample in those cases, before any rate conversion.
#[derive(Default)]
pub(super) struct SourceTimeline {
    previous_pts: Option<i64>,
    position: i64,
    pub(super) end: i64,
}

impl SourceTimeline {
    pub(super) fn advance(&mut self, pts: i64, duration: i64) -> i64 {
        if let Some(prev) = self.previous_pts.replace(pts) {
            self.position = if pts > prev {
                self.position.saturating_add(pts.saturating_sub(prev))
            } else {
                self.end
            };
        }
        self.end = self.position.saturating_add(duration);
        self.position
    }
}

/// Map each source timestamp to a presentation slot. Keeping the first frame
/// in each slot avoids duplicate frames and lets gaps in VFR footage stay gaps.
pub fn transcode_timestamp(rel_hns: i64, source: FrameRate, target: FrameRate) -> i64 {
    if source == target {
        return rel_hns;
    }
    let half_step = (5_000_000.0 / source.fps()).round() as i64;
    let period = 10_000_000_i128 * i128::from(target.denominator);
    let rate = i128::from(target.numerator);
    let slot = i128::from(rel_hns.saturating_add(half_step)) * rate / period;
    (slot * period / rate) as i64
}

/// Resolves `(mean_bitrate, max_bitrate, enc_quality)` strictly downward-only based on the
/// source video's dynamic bitrate:
/// - `bitrate_percent == 0` (Auto): starts from the resolution/FPS preset target (or source-matched
///   bitrate for `Original`) and strictly clamps below `90%` of `source_bps * crop_area_ratio`.
/// - `bitrate_percent in 10..=95`: targets `source_bps * crop_area_ratio * (bitrate_percent / 100)`
///   (capped at H.264 encoder ceiling `120 Mbps` and floor `250 kbps`), strictly scaling downward
///   from the original file so compressed copies never exceed the original size!
#[allow(clippy::too_many_arguments)]
pub fn resolve_downward_bitrate(
    preset: ImportResolution,
    dst_w: u32,
    dst_h: u32,
    dst_fps: u32,
    base_bitrate: u32,
    bitrate_percent: u8,
    src_file_bytes: u64,
    total_dur_hns: Option<i64>,
    crop_area_ratio: f64,
) -> (u32, u32, u32) {
    let area = crop_area_ratio.clamp(0.15, 1.0);
    let src_bps: Option<f64> = total_dur_hns.and_then(|dur_hns| {
        if dur_hns >= 1_000_000 && src_file_bytes > 0 {
            let secs = dur_hns as f64 / 10_000_000.0;
            Some((src_file_bytes as f64 * 8.0) / secs)
        } else {
            None
        }
    });

    let preset_desired: u32 = if preset == ImportResolution::Original {
        let eff_bytes = (src_file_bytes as f64 * area).round() as u64;
        compute_original_matched_bitrate(dst_w, dst_h, eff_bytes, total_dur_hns, base_bitrate)
    } else if dst_fps > 35 {
        ((base_bitrate as f64) * 1.4).round() as u32
    } else {
        base_bitrate
    };

    if let Some(sbps) = src_bps {
        let eff_src_bps = sbps * area;
        // Strictly downward-only ceiling: never exceed 90% of effective source bitrate in Auto,
        // or the user's explicit downward percentage (10%..=95%) when chosen.
        let mean: u32 = if bitrate_percent > 0 {
            let pct = (bitrate_percent.clamp(10, 95) as f64) / 100.0;
            ((eff_src_bps * pct).round() as u64).clamp(250_000, 120_000_000) as u32
        } else {
            let auto_cap = ((eff_src_bps * 0.90).round() as u64).clamp(250_000, 120_000_000) as u32;
            preset_desired.min(auto_cap).max(250_000)
        };
        let peak_limit = ((eff_src_bps * 1.08).round() as u64)
            .clamp(mean as u64, 140_000_000) as u32;
        let max_br = (((mean as f64) * 1.45).round() as u32)
            .min(peak_limit)
            .max(mean);
        let enc_q = if bitrate_percent > 0 && bitrate_percent <= 50 {
            82
        } else if mean >= 18_000_000 {
            90
        } else if mean >= 10_000_000 {
            86
        } else {
            82
        };
        (mean, max_br, enc_q)
    } else {
        let pct = if bitrate_percent > 0 {
            (bitrate_percent.clamp(10, 95) as f64) / 100.0
        } else {
            1.0
        };
        let mean = ((preset_desired as f64) * pct).round().max(500_000.0) as u32;
        let max_br = ((mean as f64) * 1.6).min(140_000_000.0) as u32;
        (mean, max_br.max(mean), 88)
    }
}

/// Computes a near-lossless source-matched target bitrate for `ImportResolution::Original`:
/// allocates `125%` of the source file's average bitrate (plenty of headroom for B-frame + multi-ref
/// HQ H.264 re-encoding without bloating lightweight 3 Mbps sources 7× with a rigid 22 Mbps floor!).
/// Uses a gentle resolution-aware minimum floor when source bitrate is known, falling back to
/// `floor_bitrate` only when duration/size metadata is unavailable.
pub fn compute_original_matched_bitrate(
    dst_w: u32,
    dst_h: u32,
    src_file_bytes: u64,
    total_dur_hns: Option<i64>,
    floor_bitrate: u32,
) -> u32 {
    let long = dst_w.max(dst_h);
    let known_src_min: u32 = if long >= 3200 {
        14_000_000
    } else if long > 2000 {
        6_000_000
    } else if long >= 1600 {
        4_000_000
    } else {
        2_500_000
    };
    let max_cap: u32 = if long >= 3200 {
        120_000_000
    } else {
        75_000_000
    };
    if let Some(dur_hns) = total_dur_hns {
        if dur_hns >= 1_000_000 && src_file_bytes > 0 {
            let secs = dur_hns as f64 / 10_000_000.0;
            let src_bps = (src_file_bytes as f64 * 8.0) / secs;
            let matched = (src_bps * 1.25).round() as u64;
            return (matched.clamp(known_src_min as u64, max_cap as u64)) as u32;
        }
    }
    floor_bitrate.clamp(known_src_min, max_cap)
}

