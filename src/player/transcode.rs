use std::path::{Path, PathBuf};

use windows::core::{Interface, HSTRING};
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFMediaType, IMFSample, IMFSourceReader, MFCreateAttributes, MFCreateMediaType,
    MFCreateSinkWriterFromURL, MFCreateSourceReaderFromURL, MFMediaType_Video, MFShutdown,
    MFStartup, MFVideoFormat_H264, MFVideoFormat_NV12, MFSTARTUP_LITE, MF_MT_AVG_BITRATE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READER_ALL_STREAMS,
    MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use crate::config::{atomic_replace_file, is_mp4_file, AppConfig, ImportResolution};

/// Lightweight zero-dependency video dimension probe using Windows Media Foundation.
pub fn probe_video_dimensions(input_path: &str) -> Option<(u32, u32)> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mf_ok = MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok();
        let dims = if mf_ok {
            let d = probe_dimensions_inner(input_path);
            let _ = MFShutdown();
            d
        } else {
            None
        };
        CoUninitialize();
        dims
    }
}

unsafe fn probe_dimensions_inner(input_path: &str) -> Option<(u32, u32)> {
    let reader = MFCreateSourceReaderFromURL(&HSTRING::from(input_path), None).ok()?;
    let native_mt = reader
        .GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0)
        .ok()?;
    let packed_sz = native_mt.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
    let w = (packed_sz >> 32) as u32;
    let h = (packed_sz & 0xFFFF_FFFF) as u32;
    if w >= 2 && h >= 2 {
        Some((w, h))
    } else {
        None
    }
}

/// Details returned when an imported `.mp4` is detected as oversized / heavy enough that
/// creating a compressed copy would meaningfully reduce GPU/memory overhead.
#[derive(Debug, Clone)]
pub struct OversizeInfo {
    pub width: u32,
    pub height: u32,
    pub size_mb: f64,
}

/// Inspects an `.mp4` file and returns `Some(OversizeInfo)` ONLY when the video is oversized
/// enough to risk noticeably higher GPU/RAM usage and compressing to `preset` yields a real reduction:
/// - Resolution exceeds the chosen preset cap (default `2K` = `2560×1440`, e.g. 4K `3840×2160`), OR
/// - File size exceeds `120 MB` (very high bitrate for a looping desktop wallpaper).
/// Returns `None` when `preset == ImportResolution::Original` or the file is already lightweight.
pub fn inspect_mp4_oversize(input_path: &str, preset: ImportResolution) -> Option<OversizeInfo> {
    if !is_mp4_file(Path::new(input_path)) {
        return None;
    }
    let (cap_long, cap_short) = preset.caps()?;
    let size_bytes = std::fs::metadata(input_path).map(|m| m.len()).unwrap_or(0);
    let size_mb = size_bytes as f64 / (1024.0 * 1024.0);
    let (w, h) = probe_video_dimensions(input_path)?;
    if should_suggest_compression(w, h, size_bytes, cap_long, cap_short) {
        Some(OversizeInfo {
            width: w,
            height: h,
            size_mb,
        })
    } else {
        None
    }
}

pub fn should_suggest_compression(
    w: u32,
    h: u32,
    size_bytes: u64,
    cap_long: u32,
    cap_short: u32,
) -> bool {
    let long = w.max(h);
    let short = w.min(h);
    let exceeds_res = long > cap_long || short > cap_short;
    let heavy_file = size_bytes >= 120 * 1024 * 1024;
    exceeds_res || heavy_file
}

/// Returns `true` if `input_path` is a non-`.mp4` resource that must be converted into H.264 MP4
/// before entering TinyFlow's pure-MP4 wallpaper engine.
pub fn needs_mp4_conversion(input_path: &str) -> bool {
    !is_mp4_file(Path::new(input_path))
}

/// Zero-dependency Windows Media Foundation offline H.264 MP4 converter & resolution compressor.
/// Strips audio completely, caps resolution to the user's selected `ImportResolution` preset
/// (orientation-aware, even-aligned), caps FPS to <= 30, and atomically writes an NV12-friendly
/// H.264 MP4 into `%LOCALAPPDATA%\TinyFlow\optimized\`.
pub fn transcode_to_mp4(input_path: &str, preset: ImportResolution) -> Result<PathBuf, String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mf_ok = MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok();
        let res = if mf_ok {
            let r = transcode_inner(input_path, preset);
            let _ = MFShutdown();
            r
        } else {
            Err("MFStartup failed".to_string())
        };
        CoUninitialize();
        crate::player::trim_working_set();
        res
    }
}

unsafe fn open_transcode_reader(input_path: &str, advanced_vp: bool) -> Result<IMFSourceReader, String> {
    let mut r_attrs: Option<IMFAttributes> = None;
    MFCreateAttributes(&mut r_attrs, 3).map_err(|e| e.to_string())?;
    let r_attrs = r_attrs.unwrap();
    let _ = r_attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
    if advanced_vp {
        let _ = r_attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1);
    } else {
        let _ = r_attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1);
    }

    let reader = MFCreateSourceReaderFromURL(&HSTRING::from(input_path), &r_attrs)
        .map_err(|e| format!("open source failed: {e}"))?;
    let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
    reader
        .SetStreamSelection(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, true)
        .map_err(|e| format!("select video failed: {e}"))?;
    Ok(reader)
}

unsafe fn configure_reader_nv12(
    reader: &IMFSourceReader,
    target_size: Option<(u32, u32)>,
) -> Result<(u32, u32), String> {
    let dec_mt: IMFMediaType = MFCreateMediaType().map_err(|e| e.to_string())?;
    dec_mt
        .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
        .map_err(|e| e.to_string())?;
    dec_mt
        .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
        .map_err(|e| e.to_string())?;
    if let Some((w, h)) = target_size {
        let _ = dec_mt.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | (h as u64));
    }
    reader
        .SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &dec_mt)
        .map_err(|e| format!("set NV12 reader type failed: {e}"))?;

    let cur_mt = reader
        .GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32)
        .map_err(|e| e.to_string())?;
    let cur_sz = cur_mt.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
    let actual_w = (((cur_sz >> 32) as u32) & !1).max(2);
    let actual_h = (((cur_sz & 0xFFFF_FFFF) as u32) & !1).max(2);
    Ok((actual_w, actual_h))
}

unsafe fn transcode_inner(input_path: &str, preset: ImportResolution) -> Result<PathBuf, String> {
    let in_p = Path::new(input_path);
    if !in_p.exists() {
        return Err("source video does not exist".to_string());
    }

    let out_dir = AppConfig::config_dir().join("optimized");
    std::fs::create_dir_all(&out_dir).map_err(|e| format!("mkdir failed: {e}"))?;
    let raw_stem = in_p
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("wallpaper");
    let base_stem = strip_resolution_suffix(raw_stem);
    let out_path = out_dir.join(format!("{}_{}.mp4", base_stem, preset.file_tag()));
    let tmp_path = out_dir.join(format!(
        "{}_{}.{}.tmp.mp4",
        base_stem,
        preset.file_tag(),
        std::process::id()
    ));

    let mut reader = open_transcode_reader(input_path, false)?;

    // Inspect native dimensions & FPS
    let native_mt = reader
        .GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0)
        .map_err(|e| format!("get native media type failed: {e}"))?;
    let packed_sz = native_mt
        .GetUINT64(&MF_MT_FRAME_SIZE)
        .unwrap_or((1920u64 << 32) | 1080);
    let src_w = ((packed_sz >> 32) as u32).max(2);
    let src_h = ((packed_sz & 0xFFFF_FFFF) as u32).max(2);

    let packed_fps = native_mt
        .GetUINT64(&MF_MT_FRAME_RATE)
        .unwrap_or((30u64 << 32) | 1);
    let src_fps_num = (packed_fps >> 32) as u32;
    let src_fps_den = (packed_fps & 0xFFFF_FFFF) as u32;
    let src_fps = if src_fps_num > 0 && src_fps_den > 0 {
        (src_fps_num as f64 / src_fps_den as f64).clamp(1.0, 240.0)
    } else {
        30.0
    };

    let (dst_w, dst_h, bitrate) = compute_target_size_for_preset(src_w, src_h, preset);
    let dst_fps: u32 = if src_fps <= 25.5 { 24 } else { 30 };

    // Request NV12 output at target compressed resolution, falling back to Advanced Video Processing
    // (handles 10-bit/HLG MOVs and hardware scaling cleanly) if standard video processing declines.
    let (actual_w, actual_h) = match configure_reader_nv12(&reader, Some((dst_w, dst_h))) {
        Ok(sz) => sz,
        Err(_) => {
            if let Ok(adv_reader) = open_transcode_reader(input_path, true) {
                if let Ok(sz) = configure_reader_nv12(&adv_reader, Some((dst_w, dst_h))) {
                    reader = adv_reader;
                    sz
                } else {
                    let sz = configure_reader_nv12(&adv_reader, None)?;
                    reader = adv_reader;
                    sz
                }
            } else {
                configure_reader_nv12(&reader, None)?
            }
        }
    };

    // Create Media Foundation Sink Writer (hardware H.264 encoder when available, audio-less!)
    let mut w_attrs: Option<IMFAttributes> = None;
    MFCreateAttributes(&mut w_attrs, 2).map_err(|e| e.to_string())?;
    let w_attrs = w_attrs.unwrap();
    let _ = w_attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);

    let _ = std::fs::remove_file(&tmp_path);
    let sink = MFCreateSinkWriterFromURL(&HSTRING::from(tmp_path.as_os_str()), None, &w_attrs)
        .map_err(|e| format!("create sink writer failed: {e}"))?;

    // If the SourceReader already scaled to (dst_w, dst_h), actual == dst.
    // Otherwise let the SinkWriter output at (dst_w, dst_h), falling back to (actual_w, actual_h)
    // if the encoder MFT requires matching input/output dimensions.
    let build_h264_type = |w: u32, h: u32, br: u32| -> Result<IMFMediaType, String> {
        let mt: IMFMediaType = MFCreateMediaType().map_err(|e| e.to_string())?;
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| e.to_string())?;
        mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)
            .map_err(|e| e.to_string())?;
        mt.SetUINT32(&MF_MT_AVG_BITRATE, br)
            .map_err(|e| e.to_string())?;
        mt.SetUINT32(&MF_MT_INTERLACE_MODE, 2)
            .map_err(|e| e.to_string())?;
        mt.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | (h as u64))
            .map_err(|e| e.to_string())?;
        mt.SetUINT64(&MF_MT_FRAME_RATE, ((dst_fps as u64) << 32) | 1u64)
            .map_err(|e| e.to_string())?;
        mt.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1u64)
            .map_err(|e| e.to_string())?;
        Ok(mt)
    };

    let build_nv12_type = |w: u32, h: u32| -> Result<IMFMediaType, String> {
        let mt: IMFMediaType = MFCreateMediaType().map_err(|e| e.to_string())?;
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| e.to_string())?;
        mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
            .map_err(|e| e.to_string())?;
        mt.SetUINT32(&MF_MT_INTERLACE_MODE, 2)
            .map_err(|e| e.to_string())?;
        mt.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | (h as u64))
            .map_err(|e| e.to_string())?;
        mt.SetUINT64(&MF_MT_FRAME_RATE, ((dst_fps as u64) << 32) | 1u64)
            .map_err(|e| e.to_string())?;
        mt.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1u64)
            .map_err(|e| e.to_string())?;
        Ok(mt)
    };

    let enc_in = build_nv12_type(actual_w, actual_h)?;
    let (sink, stream_idx) = {
        let enc_out = build_h264_type(dst_w, dst_h, bitrate)?;
        let idx = sink
            .AddStream(&enc_out)
            .map_err(|e| format!("add H264 stream failed: {e}"))?;
        if sink.SetInputMediaType(idx, &enc_in, None).is_ok() {
            (sink, idx)
        } else {
            drop(sink);
            let _ = std::fs::remove_file(&tmp_path);
            let sink2 =
                MFCreateSinkWriterFromURL(&HSTRING::from(tmp_path.as_os_str()), None, &w_attrs)
                    .map_err(|e| format!("create sink writer fallback failed: {e}"))?;
            let (_, _, fallback_br) = compute_target_size_for_preset(actual_w, actual_h, ImportResolution::Original);
            let enc_out2 = build_h264_type(actual_w, actual_h, fallback_br)?;
            let idx2 = sink2
                .AddStream(&enc_out2)
                .map_err(|e| format!("add H264 fallback stream failed: {e}"))?;
            sink2
                .SetInputMediaType(idx2, &enc_in, None)
                .map_err(|e| format!("set sink input type failed: {e}"))?;
            (sink2, idx2)
        }
    };

    sink.BeginWriting()
        .map_err(|e| format!("BeginWriting failed: {e}"))?;

    let frame_dur_hns: i64 = 10_000_000 / dst_fps as i64;
    let mut next_keep_ts: i64 = 0;
    let mut written_frames: i64 = 0;

    let write_res: Result<(), String> = (|| {
        loop {
            let mut flags = 0u32;
            let mut ts = 0i64;
            let mut sample: Option<IMFSample> = None;
            reader
                .ReadSample(
                    MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut ts),
                    Some(&mut sample),
                )
                .map_err(|e| format!("ReadSample failed: {e}"))?;

            if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                break;
            }
            let Some(sample) = sample else {
                continue;
            };

            // Frame-rate decimation for >30fps sources (keeps natural 1.0x duration)
            if src_fps > (dst_fps as f64 + 1.0) && ts < next_keep_ts {
                continue;
            }
            next_keep_ts = ts + frame_dur_hns - (frame_dur_hns / 4);

            let out_ts = written_frames * frame_dur_hns;
            let _ = sample.SetSampleTime(out_ts);
            let _ = sample.SetSampleDuration(frame_dur_hns);
            let _ = sample.cast::<IMFAttributes>();
            sink.WriteSample(stream_idx, &sample)
                .map_err(|e| format!("WriteSample failed: {e}"))?;
            written_frames += 1;
        }
        sink.Finalize()
            .map_err(|e| format!("Finalize failed: {e}"))?;
        Ok(())
    })();

    drop(sink);
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }

    if written_frames == 0 {
        let _ = std::fs::remove_file(&tmp_path);
        return Err("no frames transcoded".to_string());
    }

    atomic_replace_file(&tmp_path, &out_path).map_err(|e| format!("replace failed: {e}"))?;
    Ok(out_path)
}

/// Strips a previously appended TinyFlow resolution tag so re-compressing never stacks suffixes.
pub fn strip_resolution_suffix(stem: &str) -> &str {
    for suffix in ["_720p", "_1080p", "_2k", "_orig", "_eco"] {
        if let Some(stripped) = stem.strip_suffix(suffix) {
            if !stripped.is_empty() {
                return stripped;
            }
        }
    }
    stem
}

/// Computes orientation-aware, even-aligned H.264 target dimensions & bitrate for an `ImportResolution`.
pub fn compute_target_size_for_preset(
    src_w: u32,
    src_h: u32,
    preset: ImportResolution,
) -> (u32, u32, u32) {
    let (dst_w, dst_h) = match preset.caps() {
        Some((cap_long, cap_short)) => {
            let (max_w, max_h) = if src_h > src_w {
                (cap_short.max(2), cap_long.max(2))
            } else {
                (cap_long.max(2), cap_short.max(2))
            };
            let scale = (max_w as f64 / src_w.max(2) as f64)
                .min(max_h as f64 / src_h.max(2) as f64)
                .min(1.0);
            let w = (((src_w as f64 * scale).round() as u32) & !1).max(2);
            let h = (((src_h as f64 * scale).round() as u32) & !1).max(2);
            (w, h)
        }
        None => ((src_w & !1).max(2), (src_h & !1).max(2)),
    };

    let long = dst_w.max(dst_h);
    let bitrate = if long >= 3200 {
        16_000_000
    } else if long > 2000 {
        8_000_000
    } else if long >= 1600 {
        5_000_000
    } else {
        3_000_000
    };
    (dst_w, dst_h, bitrate)
}

#[cfg(test)]
mod tests {
    use super::*;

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
            (1280, 720, 3_000_000)
        );
        assert_eq!(
            compute_target_size_for_preset(3840, 2160, ImportResolution::P1080),
            (1920, 1080, 5_000_000)
        );
        assert_eq!(
            compute_target_size_for_preset(3840, 2160, ImportResolution::P1440),
            (2560, 1440, 8_000_000)
        );
        assert_eq!(
            compute_target_size_for_preset(3840, 2160, ImportResolution::Original),
            (3840, 2160, 16_000_000)
        );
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
        // Default 2K cap (2560x1440):
        // - Normal 1080p (15 MB) -> no prompt
        assert!(!should_suggest_compression(1920, 1080, 15 * 1024 * 1024, 2560, 1440));
        // - Normal 2K (35 MB) -> no prompt
        assert!(!should_suggest_compression(2560, 1440, 35 * 1024 * 1024, 2560, 1440));
        // - Portrait 1440x2560 (30 MB) -> no prompt
        assert!(!should_suggest_compression(1440, 2560, 30 * 1024 * 1024, 2560, 1440));
        // - 4K 3840x2160 (40 MB) -> prompt!
        assert!(should_suggest_compression(3840, 2160, 40 * 1024 * 1024, 2560, 1440));
        // - Heavy 150 MB 1080p -> prompt!
        assert!(should_suggest_compression(1920, 1080, 150 * 1024 * 1024, 2560, 1440));
    }
}
