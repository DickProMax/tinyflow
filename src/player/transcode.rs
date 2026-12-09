use std::path::{Path, PathBuf};

use windows::core::{HSTRING, Interface};
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFMediaType, IMFSample, MFCreateAttributes, MFCreateMediaType,
    MFCreateSinkWriterFromURL, MFCreateSourceReaderFromURL, MFMediaType_Video, MFShutdown,
    MFStartup, MFVideoFormat_H264, MFVideoFormat_NV12, MFSTARTUP_LITE, MF_MT_AVG_BITRATE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READER_ALL_STREAMS,
    MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use crate::config::AppConfig;

/// Zero-dependency Media Foundation offline eco-optimizer (no FFmpeg needed!).
/// Strips audio completely, caps resolution to <= 1920x1080 (even-aligned), caps FPS to <= 30,
/// and encodes hardware-friendly H.264 High/Main MP4 into `%LOCALAPPDATA%\TinyFlow\optimized\`.
pub fn optimize_video_for_eco(input_path: &str) -> Result<PathBuf, String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mf_ok = MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok();
        let res = if mf_ok {
            let r = transcode_inner(input_path);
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

unsafe fn transcode_inner(input_path: &str) -> Result<PathBuf, String> {
    let in_p = Path::new(input_path);
    if !in_p.exists() {
        return Err("source video does not exist".to_string());
    }

    let out_dir = AppConfig::config_dir().join("optimized");
    std::fs::create_dir_all(&out_dir).map_err(|e| format!("mkdir failed: {e}"))?;
    let stem = in_p
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("wallpaper");
    let out_path = out_dir.join(format!("{}_eco.mp4", stem));

    // Reader with Advanced Video Processing enabled (handles rotated QuickTime `.mov`, 10-bit/4:2:2/RGB MOV).
    let in_url = HSTRING::from(input_path);
    let reader = {
        let mut r_attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut r_attrs, 3).map_err(|e| e.to_string())?;
        let r_attrs = r_attrs.unwrap();
        let _ = r_attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
        let _ = r_attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1);
        MFCreateSourceReaderFromURL(&in_url, &r_attrs).or_else(|_| {
            let mut fb: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut fb, 3)?;
            let fb = fb.unwrap();
            let _ = fb.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
            let _ = fb.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1);
            MFCreateSourceReaderFromURL(&in_url, &fb)
        })
    }
    .map_err(|e| format!("open source failed: {e}"))?;
    let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
    reader
        .SetStreamSelection(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, true)
        .map_err(|e| format!("select video failed: {e}"))?;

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
    let src_fps_num = ((packed_fps >> 32) as u32).max(1);
    let src_fps_den = ((packed_fps & 0xFFFF_FFFF) as u32).max(1);
    let src_fps = (src_fps_num as f64 / src_fps_den as f64).clamp(1.0, 240.0);

    // Auto-adapt target resolution to the connected display (clamped to eco-friendly <= 2560x1600)
    // and respect video orientation so portrait videos aren't crushed into landscape bounds.
    let (cap_long, cap_short) = detect_eco_display_caps();
    let (dst_w, dst_h, bitrate) = compute_eco_target_size(src_w, src_h, cap_long, cap_short);
    let dst_fps: u32 = if src_fps <= 25.5 { 24 } else { 30 };

    // Request NV12 output from reader at target resolution (fall back to native size if source rejects scaling).
    let dec_mt: IMFMediaType = MFCreateMediaType().map_err(|e| e.to_string())?;
    dec_mt
        .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
        .map_err(|e| e.to_string())?;
    dec_mt
        .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
        .map_err(|e| e.to_string())?;
    let _ = dec_mt.SetUINT64(
        &MF_MT_FRAME_SIZE,
        ((dst_w as u64) << 32) | (dst_h as u64),
    );
    if reader
        .SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &dec_mt)
        .is_err()
    {
        let fallback_mt: IMFMediaType = MFCreateMediaType().map_err(|e| e.to_string())?;
        fallback_mt
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| e.to_string())?;
        fallback_mt
            .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
            .map_err(|e| e.to_string())?;
        reader
            .SetCurrentMediaType(
                MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                None,
                &fallback_mt,
            )
            .map_err(|e| format!("set NV12 reader type failed: {e}"))?;
    }

    // Re-read actual reader size (in case MFT kept native dimensions)
    let cur_mt = reader
        .GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32)
        .map_err(|e| e.to_string())?;
    let cur_sz = cur_mt
        .GetUINT64(&MF_MT_FRAME_SIZE)
        .unwrap_or(((dst_w as u64) << 32) | (dst_h as u64));
    let actual_w = (((cur_sz >> 32) as u32) & !1).max(2);
    let actual_h = (((cur_sz & 0xFFFF_FFFF) as u32) & !1).max(2);

    // Create Media Foundation Sink Writer (hardware H.264 encoder when available, audio-less!)
    let mut w_attrs: Option<IMFAttributes> = None;
    MFCreateAttributes(&mut w_attrs, 2).map_err(|e| e.to_string())?;
    let w_attrs = w_attrs.unwrap();
    let _ = w_attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);

    let sink = MFCreateSinkWriterFromURL(&HSTRING::from(out_path.as_os_str()), None, &w_attrs)
        .map_err(|e| format!("create sink writer failed: {e}"))?;

    let enc_out: IMFMediaType = MFCreateMediaType().map_err(|e| e.to_string())?;
    enc_out
        .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
        .map_err(|e| e.to_string())?;
    enc_out
        .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)
        .map_err(|e| e.to_string())?;
    enc_out
        .SetUINT32(&MF_MT_AVG_BITRATE, bitrate)
        .map_err(|e| e.to_string())?;
    enc_out
        .SetUINT32(&MF_MT_INTERLACE_MODE, 2) // MFVideoInterlace_Progressive
        .map_err(|e| e.to_string())?;
    enc_out
        .SetUINT64(
            &MF_MT_FRAME_SIZE,
            ((actual_w as u64) << 32) | (actual_h as u64),
        )
        .map_err(|e| e.to_string())?;
    enc_out
        .SetUINT64(&MF_MT_FRAME_RATE, ((dst_fps as u64) << 32) | 1u64)
        .map_err(|e| e.to_string())?;
    enc_out
        .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1u64)
        .map_err(|e| e.to_string())?;

    let stream_idx = sink
        .AddStream(&enc_out)
        .map_err(|e| format!("add H264 stream failed: {e}"))?;

    let enc_in: IMFMediaType = MFCreateMediaType().map_err(|e| e.to_string())?;
    enc_in
        .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
        .map_err(|e| e.to_string())?;
    enc_in
        .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
        .map_err(|e| e.to_string())?;
    enc_in
        .SetUINT32(&MF_MT_INTERLACE_MODE, 2)
        .map_err(|e| e.to_string())?;
    enc_in
        .SetUINT64(
            &MF_MT_FRAME_SIZE,
            ((actual_w as u64) << 32) | (actual_h as u64),
        )
        .map_err(|e| e.to_string())?;
    enc_in
        .SetUINT64(&MF_MT_FRAME_RATE, ((dst_fps as u64) << 32) | 1u64)
        .map_err(|e| e.to_string())?;
    enc_in
        .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1u64)
        .map_err(|e| e.to_string())?;

    sink.SetInputMediaType(stream_idx, &enc_in, None)
        .map_err(|e| format!("set sink input type failed: {e}"))?;
    sink.BeginWriting()
        .map_err(|e| format!("BeginWriting failed: {e}"))?;

    let frame_dur_hns: i64 = 10_000_000 / dst_fps as i64;
    let mut next_keep_ts: i64 = 0;
    let mut written_frames: i64 = 0;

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
        let _ = sample.cast::<windows::Win32::Media::MediaFoundation::IMFAttributes>();
        sink.WriteSample(stream_idx, &sample)
            .map_err(|e| format!("WriteSample failed: {e}"))?;
        written_frames += 1;
    }

    sink.Finalize()
        .map_err(|e| format!("Finalize failed: {e}"))?;

    if written_frames == 0 {
        let _ = std::fs::remove_file(&out_path);
        return Err("no frames transcoded".to_string());
    }

    Ok(out_path)
}

pub(crate) fn detect_eco_display_caps() -> (u32, u32) {
    let monitors = crate::desktop::enumerate_monitors();
    let mut best_long = 1920u32;
    let mut best_short = 1080u32;
    for m in monitors {
        let w = m.width().max(2) as u32;
        let h = m.height().max(2) as u32;
        let long = w.max(h);
        let short = w.min(h);
        if long * short > best_long * best_short {
            best_long = long;
            best_short = short;
        }
    }
    (best_long.clamp(1920, 2560), best_short.clamp(1080, 1600))
}

/// Computes orientation-aware, even-aligned eco transcode dimensions & H.264 bitrate.
pub fn compute_eco_target_size(
    src_w: u32,
    src_h: u32,
    cap_long: u32,
    cap_short: u32,
) -> (u32, u32, u32) {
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
    let bitrate = if long > 2000 {
        7_000_000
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
        let (w, h, _) = compute_eco_target_size(1080, 1920, 2560, 1600);
        assert_eq!((w, h), (1080, 1920));
    }

    #[test]
    fn downscales_4k_to_display_eco_cap_cleanly() {
        let (w, h, br) = compute_eco_target_size(3840, 2160, 2560, 1600);
        assert_eq!((w, h), (2560, 1440));
        assert_eq!(br, 7_000_000);
        let (w2, h2, br2) = compute_eco_target_size(3840, 2160, 1920, 1080);
        assert_eq!((w2, h2), (1920, 1080));
        assert_eq!(br2, 5_000_000);
    }
}
