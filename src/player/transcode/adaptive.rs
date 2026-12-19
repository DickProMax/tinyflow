//! Opt-in, native-resolution optimization. Decisions use the decoder surfaces
//! actually returned on the playback adapter, not the encoder's requested profile.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use windows::core::HSTRING;
use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};

use crate::config::{ImportResolution, PlaybackMode};
use crate::player::decoder::{
    decoder_array_bytes, DecodedFrame, FrameRate, VideoColorSpace, VideoDecoder,
};
use crate::player::gpu::GpuContext;

use super::encoder::{run_encode_pass, with_encoder, OutputFormat, TempFileGuard};
use super::family::compute_copy_path;
use super::plan::{compute_target_size_for_preset, resolve_downward_bitrate, TranscodeProgress};
use super::quality::{FrameSample, Quality};

const TRIAL_FRAMES: i64 = 24;
const PTS_TOLERANCE: i64 = 10_000; // One millisecond in Media Foundation ticks.
const MINIMAL: (u32, u32) = (1, 0);
const SINGLE_B: (u32, u32) = (2, 1);
const PAIRED_B: (u32, u32) = (2, 2);
const LARGE_SLICE_BYTES: u64 = 8 * 1024 * 1024;
const BALANCED_DETAIL_LIMIT: f64 = 5.0;

/// These are floors for each sampled frame, not estimates of full-video VMAF.
fn passes_quality(mode: PlaybackMode, q: Quality) -> bool {
    let (mean, tail, chroma, local_luma, local_chroma) = match mode {
        PlaybackMode::LowUsage => (0.960, 0.85, 3.0, 12.0, 16.0),
        PlaybackMode::Balanced => (0.980, 0.95, 2.0, 8.0, 10.0),
        PlaybackMode::HighFidelity => (0.995, 0.97, 1.0, 4.0, 6.0),
    };
    q.mean_ssim >= mean
        && q.worst_ssim >= tail
        && q.chroma_mae <= chroma
        && q.detail_rmse <= local_luma
        && q.peak_chroma_mae <= local_chroma
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Encoding {
    percent: u32,
    dpb_profile: (u32, u32),
}

impl Encoding {
    fn minimal(percent: u32) -> Self {
        Self {
            percent,
            dpb_profile: MINIMAL,
        }
    }

    /// Two consecutive B pictures span three display intervals between
    /// reference pictures. Use actual timestamps to account for variable frame
    /// rates. Allow more bits as that prediction distance grows from 50 to
    /// 100 ms, and shorten the prediction chain for wider gaps.
    fn bidirectional(timestamps: &[i64]) -> Self {
        let span = timestamps
            .windows(4)
            .map(|pts| pts[3] - pts[0])
            .max()
            .unwrap_or(i64::MAX);
        if span > 1_000_000 + PTS_TOLERANCE {
            return Self {
                percent: 96,
                dpb_profile: SINGLE_B,
            };
        }
        // Round Media Foundation's 100 ns ticks to microseconds first. At
        // 48 fps a three-frame span can be 624999 or 625000 ticks.
        let span_us = (span + 5) / 10;
        let distance = ((span_us as f64 - 50_000.0) / 50_000.0).clamp(0.0, 1.0);
        Self {
            percent: 80 + (6.0 * distance).round() as u32,
            dpb_profile: PAIRED_B,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Candidate {
    encoding: Encoding,
    pool_bytes: u64,
    detail_error: f64,
}

enum Trial {
    NoSavings,
    Rejected,
    Passed(Candidate),
}

impl Trial {
    fn accepted(self) -> Option<Candidate> {
        match self {
            Self::Passed(candidate) => Some(candidate),
            _ => None,
        }
    }
}

/// For large frames, spend bits on single-reference prediction before
/// considering another decoder surface. Keep the smallest measured pool
/// that meets the sustained detail budget, then prefer lower error.
fn select_large_balanced(
    first: Option<Candidate>,
    timestamps: &[i64],
    mut trial: impl FnMut(Encoding) -> Result<Trial, String>,
) -> Option<Candidate> {
    if first.is_some_and(|c| c.detail_error <= 3.75) {
        return first;
    }
    // Leave headroom below the downward-only bitrate cap for encoder overshoot.
    let richer = trial(Encoding::minimal(93)).ok().and_then(Trial::accepted);
    let best = first
        .into_iter()
        .chain(richer)
        .filter(|c| c.detail_error <= BALANCED_DETAIL_LIMIT)
        .min_by(|a, b| {
            a.pool_bytes
                .cmp(&b.pool_bytes)
                .then_with(|| a.detail_error.total_cmp(&b.detail_error))
        });
    // Only try B pictures when neither single-reference trial meets the budget.
    best.or_else(|| trial(Encoding::bidirectional(timestamps)).ok()?.accepted())
}

fn select_encoding(
    mode: PlaybackMode,
    large_slice: bool,
    timestamps: &[i64],
    mut trial: impl FnMut(Encoding) -> Result<Trial, String>,
) -> Result<Option<Candidate>, String> {
    let first = Encoding::minimal(match mode {
        PlaybackMode::LowUsage => 65,
        PlaybackMode::Balanced => 82,
        PlaybackMode::HighFidelity => 100,
    });
    let result = trial(first)?;
    // Raising the bitrate cannot shrink a minimum-reference decoder pool.
    if matches!(result, Trial::NoSavings) {
        return Ok(None);
    }
    if large_slice && mode == PlaybackMode::Balanced {
        return Ok(select_large_balanced(result.accepted(), timestamps, trial));
    }
    let Some(candidate) = result.accepted() else {
        if first.percent == 100 {
            return Ok(None);
        }
        let retry = Encoding::minimal(100);
        return Ok(trial(retry)?.accepted());
    };
    let error = candidate.detail_error;
    if mode != PlaybackMode::Balanced || error <= 3.75 {
        return Ok(Some(candidate));
    }
    if error > 4.5 {
        let prediction = Encoding::bidirectional(timestamps);
        if let Ok(Trial::Passed(improved)) = trial(prediction) {
            if improved.detail_error <= error * 0.95 {
                return Ok(Some(improved));
            }
        }
    }
    Ok(Some(Candidate {
        encoding: Encoding::minimal(90),
        ..candidate
    }))
}

struct Probe {
    format: OutputFormat,
    duration: i64,
    pool_bytes: u64,
    large_slice: bool,
    timestamps: [i64; TRIAL_FRAMES as usize],
    samples: Vec<(i64, FrameSample)>,
}

enum Check<'a> {
    Source,
    Trial,
    Full(&'a Probe),
}

impl Probe {
    fn read(gpu: &GpuContext, path: &Path, check: Check<'_>) -> Result<Option<Self>, String> {
        let path = path.to_str().ok_or("invalid video path")?;
        let mut decoder =
            VideoDecoder::open_for_playback(path, gpu).map_err(|e| format!("open video: {e}"))?;
        let first = decoder
            .read_matching_frame(gpu, false, |_, _, _| true)
            .map_err(|e| format!("decode video: {e}"))?
            .ok_or("empty video")?;
        Ok(Self::measure(gpu, decoder, first, check))
    }

    fn measure(
        gpu: &GpuContext,
        mut decoder: VideoDecoder,
        first: DecodedFrame,
        check: Check<'_>,
    ) -> Option<Self> {
        let duration = decoder.duration_hns()?;
        let rate = decoder.frame_rate;
        let (width, height) = (first.display_width, first.display_height);
        let (w, h, _) = compute_target_size_for_preset(width, height, ImportResolution::Original);
        let color = first.color_space;
        let desc = first.texture_desc;
        let pool_bytes = decoder_array_bytes(&desc)?;
        let large_slice = pool_bytes / u64::from(desc.ArraySize) >= LARGE_SLICE_BYTES;
        // Eight slices is common on desktop decoders, not a portable lower bound.
        // Probe smaller arrays for large frames, where even one slice is expensive.
        let min_source_slices = if large_slice { 3 } else { 9 };
        if matches!(check, Check::Source) && desc.ArraySize < min_source_slices
            || (w, h) != (width, height)
            || !(1.0..=60.0).contains(&rate.fps())
            || !matches!(
                color,
                VideoColorSpace::Bt709Studio | VideoColorSpace::Bt709Full
            )
        {
            return None;
        }
        let compatible = |f: &DecodedFrame| {
            f.is_hw_decode
                && f.par_den != 0
                && f.par_num == f.par_den
                && (f.display_width, f.display_height) == (width, height)
                && f.color_space == color
                && f.texture_desc.Format == desc.Format
                && f.texture_desc.ArraySize == desc.ArraySize
                && f.texture_desc.Width == desc.Width
                && f.texture_desc.Height == desc.Height
        };
        if !compatible(&first) {
            return None;
        }
        let format = OutputFormat {
            width,
            height,
            rate,
            full_range: color == VideoColorSpace::Bt709Full,
            dpb_profile: MINIMAL,
        };
        let origin = first.timestamp_hns;
        let mut samples = vec![(0, FrameSample::capture(gpu, &first, 0)?)];
        drop(first);
        let mut timestamps = [0; TRIAL_FRAMES as usize];
        for index in 1..timestamps.len() {
            let frame = decoder
                .read_matching_frame(gpu, false, |_, _, _| true)
                .ok()??;
            let pts = frame.timestamp_hns.checked_sub(origin)?;
            if !compatible(&frame) || pts <= timestamps[index - 1] {
                return None;
            }
            timestamps[index] = pts;
            // Include both parities so a single B frame cannot dominate the trial.
            if matches!(index, 8 | 15 | 23) {
                samples.push((pts, FrameSample::capture(gpu, &frame, samples.len())?));
            }
        }

        // Seek the candidate to the actual source timestamps, including near
        // the tail. Keep only CPU tiles so the two decoders never coexist.
        let targets = match check {
            Check::Source => [20, 40, 60, 80, 95]
                .map(|pct| duration / 100 * pct)
                .to_vec(),
            Check::Trial => Vec::new(),
            Check::Full(source) => source
                .samples
                .iter()
                .skip(4)
                .map(|(pts, _)| pts.saturating_sub(PTS_TOLERANCE))
                .collect(),
        };
        for target in targets {
            if target <= samples.last()?.0 {
                continue;
            }
            // Nearby targets are cheaper to reach in decode order than by
            // repeatedly decoding from the preceding keyframe on short clips.
            let absolute = origin.checked_add(target)?;
            if target - samples.last()?.0 > 10_000_000 {
                decoder.seek_to_pts(absolute).ok()?;
            }
            let frame = decoder
                .read_matching_frame(gpu, false, |pts, _, _| pts >= absolute)
                .ok()??;
            let pts = frame.timestamp_hns.checked_sub(origin)?;
            if !compatible(&frame) || pts <= samples.last()?.0 {
                return None;
            }
            samples.push((pts, FrameSample::capture(gpu, &frame, samples.len())?));
        }
        Some(Self {
            format,
            duration,
            pool_bytes,
            large_slice,
            timestamps,
            samples,
        })
    }

    /// Return the mean local luma error after the opening keyframe. Every
    /// sample, including the first, must meet all quality floors.
    fn evaluate(&self, candidate: &Self, mode: PlaybackMode, trial: bool) -> Option<f64> {
        let expected = if trial { 4 } else { self.samples.len() };
        if !saves_memory(self.pool_bytes, candidate.pool_bytes)
            || !trial && !same_duration(self.duration, candidate.duration, self.format.rate)
            || candidate.samples.len() != expected
            || !aligned(&self.timestamps, &candidate.timestamps)
        {
            return None;
        }
        let mut detail_error = 0.0;
        for ((ts, src), (other_ts, dst)) in self.samples.iter().zip(&candidate.samples) {
            if ts.abs_diff(*other_ts) > PTS_TOLERANCE as u64 {
                return None;
            }
            let q = src.compare(dst)?;
            if !passes_quality(mode, q) {
                return None;
            }
            if *ts != 0 {
                detail_error += q.detail_rmse;
            }
        }
        let mean_error = detail_error / (expected - 1) as f64;
        // A few sharp transitions can pass the individual frame ceiling, but
        // sustained errors in the worst tiles deserve a stricter budget.
        // Leave trials unfiltered so an imperfect first pass can be improved.
        if !trial && mode == PlaybackMode::Balanced && mean_error > BALANCED_DETAIL_LIMIT {
            return None;
        }
        Some(mean_error)
    }
}

fn aligned(source: &[i64], candidate: &[i64]) -> bool {
    source.len() == candidate.len()
        && source
            .iter()
            .zip(candidate)
            .all(|(a, b)| a.abs_diff(*b) <= PTS_TOLERANCE as u64)
}

fn saves_memory(source: u64, candidate: u64) -> bool {
    candidate != 0 && u128::from(candidate) * 10 <= u128::from(source) * 9
}

fn same_duration(source: i64, candidate: i64, rate: FrameRate) -> bool {
    source.abs_diff(candidate) <= (5_000_000.0 / rate.fps()) as u64
}

fn valid_copy(
    gpu: &GpuContext,
    path: &Path,
    source: &Probe,
    bytes: u64,
    mode: PlaybackMode,
    max_pool_bytes: u64,
) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() < bytes)
        && Probe::read(gpu, path, Check::Full(source))
            .ok()
            .flatten()
            .is_some_and(|p| {
                p.pool_bytes <= max_pool_bytes && source.evaluate(&p, mode, false).is_some()
            })
}

pub fn optimize_adaptive(
    input_path: &str,
    mode: PlaybackMode,
    prefer_igpu: bool,
    progress: Option<&Arc<TranscodeProgress>>,
) -> Result<PathBuf, String> {
    let report = |fraction| {
        if let Some(p) = progress {
            p.set_file_progress(0, fraction);
        }
    };
    let result = with_encoder(|| optimize(input_path, mode, prefer_igpu, report));
    report(1.0);
    result
}

fn optimize(
    input_path: &str,
    mode: PlaybackMode,
    prefer_igpu: bool,
    report: impl Fn(f64),
) -> Result<PathBuf, String> {
    let input = Path::new(input_path);
    let original = input.to_path_buf();
    let metadata = input.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_file() {
        return Err("invalid video file".into());
    }
    let bytes = metadata.len();
    let absolute = std::path::absolute(input).map_err(|e| e.to_string())?;
    let output = compute_copy_path(&absolute, ImportResolution::Original);
    let display = crate::desktop::primary_monitor().map(|m| m.rect);
    let gpu = GpuContext::new_for_display(prefer_igpu, display).map_err(|e| e.to_string())?;
    let Some(source) = Probe::read(&gpu, input, Check::Source)? else {
        return Ok(original);
    };
    report(0.1);
    let reusable = || {
        let fresh = match (
            metadata.modified(),
            output.metadata().and_then(|m| m.modified()),
        ) {
            (Ok(input_time), Ok(copy_time)) => copy_time >= input_time,
            _ => false,
        };
        fresh && valid_copy(&gpu, &output, &source, bytes, mode, source.pool_bytes)
    };
    if output.try_exists().map_err(|e| e.to_string())? {
        return Ok(if reusable() { output } else { original });
    }

    // Reserve a sibling scratch file so final publication stays on one volume.
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let tmp = output.with_file_name(format!(".tinyflow-{}-{seq}.tmp.mp4", std::process::id()));
    std::fs::File::create_new(&tmp).map_err(|e| e.to_string())?;
    let mut guard = TempFileGuard::new(tmp.clone());
    let format = source.format;
    let (_, _, base) =
        compute_target_size_for_preset(format.width, format.height, ImportResolution::Original);
    let (mean, peak, quality) = resolve_downward_bitrate(
        ImportResolution::Original,
        format.width,
        format.height,
        format.rate.fps().round() as u32,
        base,
        0,
        bytes,
        Some(source.duration),
        1.0,
    );
    let encode = |encoding: Encoding, limit: Option<i64>| {
        let reader = VideoDecoder::open(input_path, &gpu).map_err(|e| e.to_string())?;
        let format = OutputFormat {
            dpb_profile: encoding.dpb_profile,
            ..format
        };
        let scale = |value: u32| {
            ((u64::from(value) * u64::from(encoding.percent) / 100) as u32).max(250_000)
        };
        unsafe {
            run_encode_pass(
                &gpu,
                reader,
                &tmp,
                (0, 0, format.width, format.height),
                format,
                scale(mean),
                scale(peak),
                quality,
                Some(source.duration),
                limit,
                |frac| {
                    if limit.is_none() {
                        report(0.35 + 0.6 * frac)
                    }
                },
            )
        }
    };

    let selected = select_encoding(mode, source.large_slice, &source.timestamps, |encoding| {
        if encode(encoding, Some(TRIAL_FRAMES))? != TRIAL_FRAMES {
            return Ok(Trial::Rejected);
        }
        report(0.25);
        let Some(probe) = Probe::read(&gpu, &tmp, Check::Trial).ok().flatten() else {
            return Ok(Trial::Rejected);
        };
        if !saves_memory(source.pool_bytes, probe.pool_bytes) {
            return Ok(Trial::NoSavings);
        }
        Ok(match source.evaluate(&probe, mode, true) {
            Some(detail_error) => Trial::Passed(Candidate {
                encoding,
                pool_bytes: probe.pool_bytes,
                detail_error,
            }),
            None => Trial::Rejected,
        })
    })?;
    let Some(candidate) = selected else {
        return Ok(original);
    };
    report(0.35);
    encode(candidate.encoding, None)?;
    if !valid_copy(&gpu, &tmp, &source, bytes, mode, candidate.pool_bytes) {
        return Ok(original);
    }
    let current = input.metadata().map_err(|e| e.to_string())?;
    if current.len() != bytes || current.modified().ok() != metadata.modified().ok() {
        return Ok(original);
    }

    // Publish without replacement: a simultaneous user export wins the race.
    let moved = unsafe {
        MoveFileExW(
            &HSTRING::from(tmp.as_os_str()),
            &HSTRING::from(output.as_os_str()),
            MOVEFILE_WRITE_THROUGH,
        )
    };
    if let Err(err) = moved {
        if output.exists() {
            return Ok(if reusable() { output } else { original });
        }
        return Err(err.to_string());
    }
    guard.disarm();
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use PlaybackMode::{Balanced, HighFidelity, LowUsage};

    #[test]
    fn local_detail_and_chroma_can_veto_a_good_mean() {
        let mut q = Quality {
            mean_ssim: 0.99,
            worst_ssim: 0.96,
            chroma_mae: 0.4,
            detail_rmse: 2.0,
            peak_chroma_mae: 2.0,
        };
        assert!(passes_quality(Balanced, q));
        assert!(!passes_quality(HighFidelity, q));
        q.worst_ssim = 0.94;
        assert!(passes_quality(LowUsage, q));
        assert!(!passes_quality(Balanced, q));
        q.worst_ssim = 0.99;
        q.chroma_mae = 3.5;
        assert!(!passes_quality(LowUsage, q));
        q.chroma_mae = 0.5;
        q.mean_ssim = 0.998;
        assert!(passes_quality(HighFidelity, q));
        q.peak_chroma_mae = 12.0;
        assert!(!passes_quality(Balanced, q));
        q.peak_chroma_mae = 2.0;
        q.detail_rmse = 9.0;
        assert!(!passes_quality(Balanced, q));
    }

    #[test]
    fn prediction_budget_follows_actual_reference_spacing() {
        for (step, percent, profile) in [
            (166_833, 80, PAIRED_B),
            (208_333, 82, PAIRED_B),
            (333_667, 86, PAIRED_B),
            (416_667, 96, SINGLE_B),
        ] {
            let times = [0, step, step * 2, step * 3];
            assert_eq!(
                Encoding::bidirectional(&times),
                Encoding {
                    percent,
                    dpb_profile: profile
                }
            );
        }
        let variable = [0, 166_667, 333_333, 500_000, 1_300_000];
        assert_eq!(Encoding::bidirectional(&variable).dpb_profile, SINGLE_B);
    }

    fn passed(encoding: Encoding, detail_error: f64, slices: u64) -> Trial {
        Trial::Passed(Candidate {
            encoding,
            pool_bytes: slices * 12_441_600,
            detail_error,
        })
    }

    #[test]
    fn large_frames_favor_a_smaller_measured_pool_within_quality_budget() {
        for (slices, chosen) in [(7, 93), (8, 93), (9, 82)] {
            let result = select_encoding(Balanced, true, &[], |encoding| {
                assert_eq!(encoding.dpb_profile, MINIMAL);
                Ok(match encoding.percent {
                    82 => passed(encoding, 4.9, 8),
                    93 => passed(encoding, 4.3, slices),
                    _ => unreachable!(),
                })
            })
            .unwrap()
            .unwrap();
            assert_eq!(result.encoding, Encoding::minimal(chosen));
            assert_eq!(result.pool_bytes, slices.min(8) * 12_441_600);
        }
    }

    #[test]
    fn large_frames_allow_b_pictures_only_when_single_reference_misses_quality() {
        let times = [0, 333_333, 666_666, 999_999];
        let mut tried = Vec::new();
        let result = select_encoding(Balanced, true, &times, |encoding| {
            tried.push(encoding);
            Ok(match encoding.dpb_profile {
                MINIMAL => passed(encoding, 5.1, 8),
                PAIRED_B => passed(encoding, 3.5, 9),
                _ => unreachable!(),
            })
        })
        .unwrap()
        .unwrap();
        assert_eq!(result.encoding.dpb_profile, PAIRED_B);
        assert_eq!(tried.len(), 3);
    }

    #[test]
    fn optional_extra_trial_keeps_a_valid_single_reference_fallback() {
        let mut calls = 0;
        let selected = select_encoding(Balanced, true, &[], |encoding| {
            calls += 1;
            if calls == 1 {
                return Ok(passed(encoding, 4.6, 8));
            }
            Err("unsupported".into())
        })
        .unwrap()
        .unwrap();
        assert_eq!(calls, 2);
        assert_eq!(selected.encoding, Encoding::minimal(82));
    }

    #[test]
    fn no_pool_savings_stop_after_one_trial_on_any_driver() {
        for mode in [LowUsage, Balanced, HighFidelity] {
            let mut calls = 0;
            let selected = select_encoding(mode, true, &[], |_| {
                calls += 1;
                Ok(Trial::NoSavings)
            })
            .unwrap();
            assert_eq!(calls, 1);
            assert_eq!(selected, None);
        }
    }

    #[test]
    fn extra_reference_requires_measured_improvement() {
        let times = [0, 166_667, 333_333, 500_000];
        for (retry, profile) in [
            (Ok(Some(4.5)), PAIRED_B),
            (Ok(Some(4.9)), MINIMAL),
            (Ok(None), MINIMAL),
            (Err("unsupported".into()), MINIMAL),
        ] {
            let mut results = [Ok(Some(5.0)), retry].into_iter();
            let choice = select_encoding(Balanced, false, &times, |encoding| {
                results
                    .next()
                    .unwrap()
                    .map(|q| q.map_or(Trial::Rejected, |error| passed(encoding, error, 8)))
            })
            .unwrap()
            .unwrap();
            assert_eq!(choice.encoding.dpb_profile, profile);
            assert!(results.next().is_none());
        }
    }

    #[test]
    fn easy_clips_and_explicit_modes_avoid_extra_trials() {
        for (mode, error, percent) in [
            (Balanced, 2.0, 82),
            (Balanced, 4.0, 90),
            (LowUsage, 6.0, 65),
            (HighFidelity, 2.0, 100),
        ] {
            let mut results = [error].into_iter();
            let choice = select_encoding(mode, false, &[], |encoding| {
                Ok(passed(encoding, results.next().unwrap(), 8))
            })
            .unwrap();
            assert_eq!(choice.unwrap().encoding, Encoding::minimal(percent));
        }
        assert_eq!(
            select_encoding(Balanced, false, &[], |_| Ok(Trial::Rejected)).unwrap(),
            None
        );
    }

    #[test]
    fn require_a_measurable_reduction_in_decoder_surfaces() {
        let frame = 12_441_600;
        assert!(saves_memory(11 * frame, 8 * frame));
        assert!(saves_memory(8 * frame, 7 * frame));
        assert!(!saves_memory(11 * frame, 10 * frame));
        assert!(!saves_memory(8 * frame, 8 * frame));
        assert!(!saves_memory(8 * frame, 0));
    }

    #[test]
    fn tolerate_container_rounding_but_reject_misaligned_frames() {
        let rate = FrameRate::new(60000, 1001);
        assert!(same_duration(30_030_000, 30_029_000, rate));
        assert!(!same_duration(30_030_000, 29_863_167, rate));
        let reference = [0, 166_833, 333_667];
        assert!(aligned(&reference, &[0, 167_000, 334_000]));
        assert!(!aligned(&reference, &[0, 333_667]));
        assert!(!aligned(&reference, &[0, 300_000, 333_667]));
    }
}
