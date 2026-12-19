use std::path::{Path, PathBuf};
use std::sync::Arc;

use windows::core::HSTRING;
use windows::Win32::Media::MediaFoundation::{
    MFCreateSourceReaderFromURL, MFShutdown, MFStartup, MFSTARTUP_LITE, MF_MT_FRAME_SIZE,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use crate::config::{is_mp4_file, ImportResolution, PlaybackMode};
use crate::player::decoder::VideoDecoder;
use crate::player::gpu::GpuContext;

use super::encoder::convert_for_import;
use super::plan::{should_suggest_compression, TranscodeOptions, TranscodeProgress};

/// Fast, zero-COM, zero-MediaFoundation video dimension probe:
/// 1. For `.mp4` files, parses the ISO BMFF `tkhd` box directly from head/tail bytes (< 0.1 ms,
///    safe to call on any thread with zero COM or MF overhead!).
/// 2. Falls back to Media Foundation ONLY when needed, with strict COM refcount pairing
///    (never calling `CoUninitialize` if `CoInitializeEx` returned `RPC_E_CHANGED_MODE`!).
pub fn probe_video_dimensions(input_path: &str) -> Option<(u32, u32)> {
    if is_mp4_file(Path::new(input_path)) {
        if let Some(dims) = probe_mp4_dimensions_fast(input_path) {
            return Some(dims);
        }
    }
    with_media_foundation(|| unsafe { probe_dimensions_inner(input_path) })
}

fn with_media_foundation<T>(probe: impl FnOnce() -> Option<T>) -> Option<T> {
    unsafe {
        let com_inited = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let mf_ok = MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok();
        let result = if mf_ok {
            let result = probe();
            let _ = MFShutdown();
            result
        } else {
            None
        };
        if com_inited {
            CoUninitialize();
        }
        result
    }
}

fn direct_import_candidate(path: &str, options: TranscodeOptions) -> bool {
    options.crop.is_none()
        && options.bitrate_percent == 0
        && Path::new(path)
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|ext| {
                ["mov", "m4v", "mkv"]
                    .iter()
                    .any(|e| ext.eq_ignore_ascii_case(e))
            })
}

/// Verify actual decoder-backed surfaces, forward progress, resume and loop seeks.
/// Media Foundation's reported frame rate can differ from a Matroska track's real cadence.
fn probe_playback(path: &str, gpu: &GpuContext) -> Option<()> {
    let mut decoder = VideoDecoder::open_for_playback(path, gpu).ok()?;
    if !decoder.last_hw_decode {
        return None;
    }
    decoder.duration_hns()?;
    let next_pts = |decoder: &mut VideoDecoder| {
        let frame = decoder
            .read_matching_frame(gpu, false, |_, _, _| true)
            .ok()??;
        frame.is_hw_decode.then_some(frame.timestamp_hns)
    };
    let first = next_pts(&mut decoder)?;
    let mut last = first;
    for _ in 0..3 {
        let next = next_pts(&mut decoder)?;
        if next <= last {
            return None;
        }
        last = next;
    }
    decoder.seek_to_pts(last).ok()?;
    if next_pts(&mut decoder)? != last {
        return None;
    }
    decoder.seek_to_start().ok()?;
    (next_pts(&mut decoder)? == first).then_some(())
}

/// Run off the UI thread. Share the tray's device or create one temporary device for the
/// batch. Drop all probe resources before a compatibility conversion allocates its own.
pub fn import_videos(
    jobs: &[(String, TranscodeOptions)],
    prefer_igpu: bool,
    active_gpu: Option<Arc<GpuContext>>,
    progress: Option<&Arc<TranscodeProgress>>,
) -> Vec<Result<PathBuf, String>> {
    let mut direct: Vec<_> = jobs
        .iter()
        .map(|(path, opts)| direct_import_candidate(path, *opts))
        .collect();
    // A later file may pass its probe before an earlier file needs conversion.
    // Only advance the percentage for consecutive completed files at the front.
    let mut completed_prefix = 0;
    if direct.contains(&true) {
        let probed = with_media_foundation(|| {
            let gpu = active_gpu.or_else(|| GpuContext::new(prefer_igpu).ok().map(Arc::new))?;
            if !gpu.has_video_support {
                return None;
            }
            for (idx, ((path, _), keep)) in jobs.iter().zip(&mut direct).enumerate() {
                if !*keep {
                    continue;
                }
                if let Some(progress) = progress {
                    progress.file_idx.store(idx as u32 + 1, std::sync::atomic::Ordering::Relaxed);
                }
                *keep = probe_playback(path, &gpu).is_some();
                if *keep && idx == completed_prefix {
                    completed_prefix += 1;
                    if let Some(progress) = progress {
                        progress.set_file_progress(idx as u32, 1.0);
                    }
                }
            }
            Some(())
        });
        if probed.is_none() {
            direct.fill(false);
        }
    }
    jobs.iter()
        .zip(direct)
        .enumerate()
        .map(|(idx, ((path, options), keep))| {
            if idx < completed_prefix {
                return Ok(PathBuf::from(path));
            }
            if let Some(progress) = progress {
                progress.set_file_progress(idx as u32, 0.0);
            }
            let result = if keep {
                Ok(PathBuf::from(path))
            } else {
                convert_for_import(path, *options, progress, idx as u32)
            };
            if let Some(progress) = progress {
                progress.set_file_progress(idx as u32, 1.0);
            }
            result
        })
        .collect()
}

/// Pure-Rust ISO BMFF `tkhd` box parser (< 0.1 ms, zero COM/MF).
fn probe_mp4_dimensions_fast(input_path: &str) -> Option<(u32, u32)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(input_path).ok()?;
    let len = f.metadata().ok()?.len();
    if len < 96 {
        return None;
    }

    // Check head (up to 256 KB for faststart MP4s)
    let head_len = len.min(256 * 1024) as usize;
    let mut buf = vec![0u8; head_len];
    if f.read_exact(&mut buf).is_ok() {
        if let Some(d) = parse_mp4_tkhd_dimensions(&buf) {
            return Some(d);
        }
    }

    // Check tail (up to 512 KB where MF SinkWriter places `moov`)
    if len > head_len as u64 {
        let tail_len = (len - head_len as u64).min(512 * 1024) as usize;
        if f.seek(SeekFrom::End(-(tail_len as i64))).is_ok() {
            buf.resize(tail_len, 0);
            if f.read_exact(&mut buf).is_ok() {
                if let Some(d) = parse_mp4_tkhd_dimensions(&buf) {
                    return Some(d);
                }
            }
        }
    }
    None
}

/// Scans ISO BMFF bytes for video `tkhd` (Track Header) atoms and extracts `(width, height)`.
pub fn parse_mp4_tkhd_dimensions(buf: &[u8]) -> Option<(u32, u32)> {
    let mut i = 0usize;
    while i + 88 <= buf.len() {
        if &buf[i..i + 4] == b"tkhd" {
            let ver = buf[i + 4];
            let off = match ver {
                0 => 80usize, // 4("tkhd") + 76(v0 fields) -> width u32 (16.16 fixed), height u32
                1 => 92usize, // 4("tkhd") + 88(v1 fields) -> width u32 (16.16 fixed), height u32
                _ => {
                    i += 4;
                    continue;
                }
            };
            if i + off + 8 <= buf.len() {
                let w_fixed = u32::from_be_bytes([
                    buf[i + off],
                    buf[i + off + 1],
                    buf[i + off + 2],
                    buf[i + off + 3],
                ]);
                let h_fixed = u32::from_be_bytes([
                    buf[i + off + 4],
                    buf[i + off + 5],
                    buf[i + off + 6],
                    buf[i + off + 7],
                ]);
                let w = w_fixed >> 16;
                let h = h_fixed >> 16;
                if (2..=16384).contains(&w) && (2..=16384).contains(&h) {
                    return Some((w, h));
                }
            }
            i += 4;
        } else {
            i += 1;
        }
    }
    None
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

#[derive(Debug, Clone, Copy, Default)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub size_bytes: u64,
}

impl VideoInfo {
    pub fn read(path: &str) -> Self {
        let size_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let (width, height) = probe_video_dimensions(path).unwrap_or_default();
        Self { width, height, size_bytes }
    }

    pub fn suggests_copy(&self, preset: ImportResolution, mode: PlaybackMode) -> bool {
        should_suggest_compression(self.width, self.height, self.size_bytes, preset, mode)
    }
}

#[test]
fn automatic_import_respects_explicit_transcode_options() {
    let mut options = TranscodeOptions::default();
    assert!(direct_import_candidate("scene.MOV", options));
    assert!(direct_import_candidate("scene.m4v", options));
    assert!(direct_import_candidate("scene.mkv", options));
    assert!(!direct_import_candidate("scene.wmv", options));
    options.bitrate_percent = 70;
    assert!(!direct_import_candidate("scene.mkv", options));
    options.bitrate_percent = 0;
    options.crop = Some(super::TranscodeCropSpec {
        monitor_w: 1600,
        monitor_h: 1200,
        cover_offset_x: 25,
        cover_offset_y: 50,
    });
    assert!(!direct_import_candidate("scene.mov", options));
}
