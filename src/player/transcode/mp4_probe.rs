use std::path::Path;

use windows::core::HSTRING;
use windows::Win32::Media::MediaFoundation::{
    MFCreateSourceReaderFromURL, MFShutdown, MFStartup, MFSTARTUP_LITE, MF_MT_FRAME_SIZE,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use crate::config::{is_mp4_file, ImportResolution};

use super::plan::should_suggest_compression;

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
    unsafe {
        let com_inited = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let mf_ok = MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok();
        let dims = if mf_ok {
            let d = probe_dimensions_inner(input_path);
            let _ = MFShutdown();
            d
        } else {
            None
        };
        if com_inited {
            CoUninitialize();
        }
        dims
    }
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
///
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

