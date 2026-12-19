use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::core::{HSTRING, Interface};
use windows::Win32::Foundation::{HWND, LPARAM, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFAttributes, IMFMediaType, IMFSample, MFCreateAttributes, MFCreateMediaType,
    MFCreateSourceReaderFromURL, MFMediaType_Video, MFShutdown, MFStartup, MFVideoFormat_RGB32,
    MFSTARTUP_LITE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{
    IShellItem, IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK,
    SIIGBF_THUMBNAILONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const WM_THUMBNAIL_READY: u32 = WM_APP + 40;

/// Target 16:9 thumbnail resolution (~506 KB BGRA per card, crisp even at 200% Win11 HiDPI).
const THUMB_TARGET_W: u32 = 480;
const THUMB_TARGET_H: u32 = 270;
/// Minimum effective 16:9 cover-crop width required to accept a Windows Shell cached thumbnail;
/// smaller cached thumbnails (e.g. Explorer's 96px or 256px buckets, or letterboxed portrait crops)
/// automatically fall back to direct Media Foundation frame extraction for full sharpness.
const SHELL_MIN_COVER_W: u32 = 360;
const SHELL_MIN_COVER_H: u32 = 202;
/// Request a 640x640 square bucket from Windows Shell so both landscape and portrait/ultrawide
/// videos pull from Explorer's high-resolution cache tier instead of the 256px/96px tiers.
const SHELL_REQUEST_SIDE: i32 = 640;
const THUMB_CACHE_MAGIC: &[u8; 8] = b"TFLWTHM1";
const MAX_THUMB_CACHE_FILES: usize = 128;
const MAX_THUMB_CACHE_BYTES: u64 = 64 * 1024 * 1024;

/// Removes TinyFlow's persistent thumbnail disk cache directory (used during uninstall).
pub fn cleanup_thumbnail_cache() {
    let dir = thumb_cache_dir();
    if dir.exists() {
        let _ = fs::remove_dir_all(&dir);
    }
}

fn thumb_cache_dir() -> PathBuf {
    crate::config::AppConfig::config_dir().join("thumbs")
}

fn compute_thumb_cache_key(path: &str, file_len: u64, mtime_secs: u64) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    let mix = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= b as u64;
            *h = h.wrapping_mul(0x100000001b3);
        }
    };
    mix(&mut h, b"tf_thumb_v1|");
    mix(&mut h, path.to_ascii_lowercase().as_bytes());
    mix(&mut h, &file_len.to_le_bytes());
    mix(&mut h, &mtime_secs.to_le_bytes());
    mix(&mut h, &THUMB_TARGET_W.to_le_bytes());
    mix(&mut h, &THUMB_TARGET_H.to_le_bytes());
    h
}

fn thumb_cache_path_for(video_path: &str) -> Option<PathBuf> {
    let meta = fs::metadata(video_path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let key = compute_thumb_cache_key(video_path, meta.len(), mtime);
    Some(thumb_cache_dir().join(format!("thumb_{key:016x}.tfth")))
}

fn load_cached_thumbnail_from(cache_path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let raw = fs::read(cache_path).ok()?;
    if raw.len() < 16 || &raw[..8] != THUMB_CACHE_MAGIC {
        return None;
    }
    let w = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
    let h = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]);
    if !(2..=640).contains(&w) || !(2..=360).contains(&h) {
        return None;
    }
    let expected_bgr = (w as usize).checked_mul(h as usize)?.checked_mul(3)?;
    if raw.len() != 16 + expected_bgr {
        return None;
    }
    let mut bgra = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for px in raw[16..].as_chunks::<3>().0 {
        bgra.push(px[0]);
        bgra.push(px[1]);
        bgra.push(px[2]);
        bgra.push(255);
    }
    Some((w, h, bgra))
}

fn save_cached_thumbnail_to(cache_path: &Path, w: u32, h: u32, bgra: &[u8]) -> std::io::Result<()> {
    let pixel_count = (w as usize) * (h as usize);
    if bgra.len() != pixel_count * 4 || !(2..=640).contains(&w) || !(2..=360).contains(&h) {
        return Ok(());
    }
    if let Some(parent) = cache_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut out = Vec::with_capacity(16 + pixel_count * 3);
    out.extend_from_slice(THUMB_CACHE_MAGIC);
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    for px in bgra.as_chunks::<4>().0 {
        out.push(px[0]);
        out.push(px[1]);
        out.push(px[2]);
    }
    let tmp = cache_path.with_extension(format!("tfth.{}.tmp", std::process::id()));
    fs::write(&tmp, &out)?;
    crate::config::atomic_replace_file(&tmp, cache_path)?;
    Ok(())
}

fn prune_thumb_cache(dir: &Path, keep_path: &Path, max_files: usize, max_bytes: u64) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut items: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !name.starts_with("thumb_") || !name.ends_with(".tfth") {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
            items.push((p, meta.len(), mtime));
        }
    }
    items.sort_by_key(|item| std::cmp::Reverse(item.2));
    let mut kept_files = 0usize;
    let mut kept_bytes = 0u64;
    for (p, len, _) in items {
        let is_keep = p == keep_path;
        if is_keep || (kept_files < max_files && kept_bytes.saturating_add(len) <= max_bytes) {
            kept_files += 1;
            kept_bytes = kept_bytes.saturating_add(len);
        } else {
            let _ = fs::remove_file(&p);
        }
    }
}

// Bound both queued decodes and BGRA results waiting for the UI, including when minimized.
const MAX_THUMB_IN_FLIGHT: usize = 4;
// Keep a small warm cache (~16 MiB at 480x270). Larger viewports must keep every visible
// tile and its neighboring rows to avoid evicting and reloading the same images each frame.
const WARM_THUMB_COUNT: usize = 32;
type ThumbnailResult = (String, Option<(u32, u32, Vec<u8>)>);

struct ThumbnailEntry {
    needed: bool,
    failed: bool,
}

/// Asynchronous sharp video thumbnail extractor:
/// 1. Fast path: asks Windows Shell for a high-res (640px) cached thumbnail.
/// 2. Quality gate: if Shell returns a low-res cached bucket (96px/256px) or fails, decodes
///    a native video frame directly via Windows Media Foundation (zero external dependencies).
/// 3. Downscales with a true area-average (box) filter to crisp 16:9 480x270 BGRA.
pub struct ThumbnailLoader {
    req_tx: Sender<String>,
    res_rx: Receiver<ThumbnailResult>,
    entries: HashMap<String, ThumbnailEntry>,
    // Pruning invalidates a result, but the worker still owns its slot until it replies.
    in_flight: HashSet<String>,
}

impl ThumbnailLoader {
    pub fn new(notify_hwnd: HWND) -> Self {
        let (req_tx, req_rx) = mpsc::channel::<String>();
        let (res_tx, res_rx) = mpsc::channel::<ThumbnailResult>();
        let hwnd_raw = notify_hwnd.0 as isize;

        thread::Builder::new()
            .name("tinyflow-thumbs".to_string())
            .spawn(move || {
                let com_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
                let mut mf_started = false;

                while let Ok(path) = req_rx.recv() {
                    // Failure also releases a slot and lets a folded card try its fallback.
                    let pixels = extract_sharp_thumbnail(&path, &mut mf_started);
                    if res_tx.send((path, pixels)).is_err() {
                        break;
                    }
                    if hwnd_raw != 0 {
                        unsafe {
                            let _ = PostMessageW(
                                HWND(hwnd_raw as *mut _),
                                WM_THUMBNAIL_READY,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                }

                if mf_started {
                    unsafe {
                        let _ = MFShutdown();
                    }
                }
                if com_ok {
                    unsafe {
                        CoUninitialize();
                    }
                }
            })
            .ok();

        Self::with_channels(req_tx, res_rx)
    }

    fn with_channels(req_tx: Sender<String>, res_rx: Receiver<ThumbnailResult>) -> Self {
        Self {
            req_tx,
            res_rx,
            entries: HashMap::new(),
            in_flight: HashSet::new(),
        }
    }

    pub fn failed(&self, path: &str) -> bool {
        self.entries.get(&path.to_ascii_lowercase()).is_some_and(|entry| entry.failed)
    }

    /// Mark a path as needed by this frame. A full queue defers it to the next completion;
    /// only a known failure should make the caller choose a different family member.
    pub fn request(&mut self, path: &str) -> bool {
        if path.is_empty() {
            return false;
        }
        let key = path.to_ascii_lowercase();
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.needed = true;
            return !entry.failed;
        }
        if self.in_flight.len() < MAX_THUMB_IN_FLIGHT && !self.in_flight.contains(&key) {
            if self.req_tx.send(path.to_owned()).is_err() {
                return false;
            }
            self.in_flight.insert(key.clone());
            self.entries.insert(key, ThumbnailEntry { needed: true, failed: false });
        }
        true
    }

    pub fn prune(&mut self, keep_paths: &[String]) {
        let keep_lower: HashSet<String> = keep_paths
            .iter()
            .map(|p| p.to_ascii_lowercase())
            .collect();
        self.entries.retain(|k, _| keep_lower.contains(k));
    }

    pub fn invalidate(&mut self, key_lower: &str) {
        // A previous decode of this path still owns its in-flight slot.
        self.entries.remove(key_lower);
    }

    pub fn begin_frame(&mut self, mut upload: impl FnMut(&str, u32, u32, &[u8]) -> bool) {
        while let Ok((path, pixels)) = self.res_rx.try_recv() {
            let key = path.to_ascii_lowercase();
            self.in_flight.remove(&key);
            // The user may have scrolled away, removed the video, or lost the GPU device.
            let Some(entry) = self.entries.get_mut(&key) else {
                continue;
            };
            if !entry.needed {
                self.entries.remove(&key);
                continue;
            }
            entry.failed = !pixels.is_some_and(|(w, h, bgra)| upload(&path, w, h, &bgra));
        }
        for entry in self.entries.values_mut() {
            entry.needed = false;
        }
    }

    /// When dropping cold entries, evict the matching Direct2D bitmaps in the same frame.
    pub fn finish_frame(&mut self) -> Vec<String> {
        if self.entries.len() <= WARM_THUMB_COUNT {
            return Vec::new();
        }
        self.entries
            .extract_if(|_, entry| !entry.needed)
            .map(|(key, _)| key)
            .collect()
    }
}

fn extract_sharp_thumbnail(path: &str, mf_started: &mut bool) -> Option<(u32, u32, Vec<u8>)> {
    let cache_path = thumb_cache_path_for(path);
    // 0. Instant persistent disk cache hit (<0.5ms, zero Shell/MF decode).
    if let Some(ref cp) = cache_path {
        if let Some(hit) = load_cached_thumbnail_from(cp) {
            return Some(hit);
        }
    }

    // 1. Try Windows Shell high-res thumbnail first (instant when Explorer already cached 1024px).
    let shell_thumb = extract_shell_thumbnail(path, SHELL_REQUEST_SIDE, SHELL_REQUEST_SIDE);
    if let Some((sw, sh, ref s_bgra)) = shell_thumb {
        let (cw, ch) = cover_16_9_source_dims(sw, sh);
        if cw >= SHELL_MIN_COVER_W && ch >= SHELL_MIN_COVER_H {
            let res = resample_cover_16_9_bgra(
                s_bgra,
                sw,
                sh,
                (sw * 4) as isize,
                false,
                THUMB_TARGET_W,
                THUMB_TARGET_H,
            );
            if let Some(ref cp) = cache_path {
                if save_cached_thumbnail_to(cp, res.0, res.1, &res.2).is_ok() {
                    prune_thumb_cache(
                        &thumb_cache_dir(),
                        cp,
                        MAX_THUMB_CACHE_FILES,
                        MAX_THUMB_CACHE_BYTES,
                    );
                }
            }
            return Some(res);
        }
    }

    // 2. Shell thumbnail was missing or came from a blurry low-res Explorer cache tier (96px/256px)
    //    or severely cropped portrait/ultrawide thumbnail -> decode a native frame directly via MF.
    if let Some(mf_thumb) = extract_mf_thumbnail(path, mf_started) {
        if let Some(ref cp) = cache_path {
            if save_cached_thumbnail_to(cp, mf_thumb.0, mf_thumb.1, &mf_thumb.2).is_ok() {
                prune_thumb_cache(
                    &thumb_cache_dir(),
                    cp,
                    MAX_THUMB_CACHE_FILES,
                    MAX_THUMB_CACHE_BYTES,
                );
            }
        }
        return Some(mf_thumb);
    }

    // 3. Last-resort fallback: if Shell returned a smaller image or icon, keep it rather than blank.
    if let Some((sw, sh, s_bgra)) = shell_thumb {
        return Some(resample_cover_16_9_bgra(
            &s_bgra,
            sw,
            sh,
            (sw * 4) as isize,
            false,
            THUMB_TARGET_W,
            THUMB_TARGET_H,
        ));
    }
    None
}

fn extract_shell_thumbnail(path: &str, max_w: i32, max_h: i32) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let hpath = HSTRING::from(path);
        let item: IShellItem = SHCreateItemFromParsingName(&hpath, None).ok()?;
        let factory: IShellItemImageFactory = item.cast().ok()?;
        let size = SIZE {
            cx: max_w,
            cy: max_h,
        };

        let hbmp = factory
            .GetImage(size, SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK)
            .or_else(|_| factory.GetImage(size, SIIGBF_BIGGERSIZEOK))
            .ok()?;

        let pixels = hbitmap_to_bgra(hbmp);
        let _ = DeleteObject(hbmp);
        pixels
    }
}

unsafe fn hbitmap_to_bgra(hbmp: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    let mut bmp = BITMAP::default();
    if GetObjectW(
        hbmp,
        std::mem::size_of::<BITMAP>() as i32,
        Some(&mut bmp as *mut _ as *mut _),
    ) == 0
    {
        return None;
    }

    let w = bmp.bmWidth.max(1) as u32;
    let h = bmp.bmHeight.unsigned_abs().max(1);
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32), // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut data = vec![0u8; (w * h * 4) as usize];
    let hdc = CreateCompatibleDC(None);
    let lines = GetDIBits(
        hdc,
        hbmp,
        0,
        h,
        Some(data.as_mut_ptr() as *mut _),
        &mut bmi,
        DIB_RGB_COLORS,
    );
    let _ = DeleteDC(hdc);
    if lines == 0 {
        return None;
    }

    // Ensure opaque alpha for video poster frames (Shell video thumbnails sometimes leave alpha = 0).
    let mut any_alpha = false;
    for chunk in data.as_chunks::<4>().0 {
        if chunk[3] != 0 {
            any_alpha = true;
            break;
        }
    }
    if !any_alpha {
        for chunk in data.as_chunks_mut::<4>().0 {
            chunk[3] = 255;
        }
    }

    Some((w, h, data))
}

/// Decodes a single native-resolution poster frame using Windows Media Foundation (`RGB32`)
/// and immediately downscales directly from the locked scanlines into crisp `480x270` BGRA
/// without allocating a full 4K intermediate copy.
fn extract_mf_thumbnail(path: &str, mf_started: &mut bool) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        if !*mf_started {
            if MFStartup(MF_VERSION, MFSTARTUP_LITE).is_err() {
                return None;
            }
            *mf_started = true;
        }

        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 2).ok()?;
        let attrs = attrs?;
        attrs
            .SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)
            .ok()?;

        let url = HSTRING::from(path);
        let reader = MFCreateSourceReaderFromURL(&url, &attrs).ok()?;
        let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
        reader
            .SetStreamSelection(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, true)
            .ok()?;

        let out_type: IMFMediaType = MFCreateMediaType().ok()?;
        out_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .ok()?;
        out_type
            .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)
            .ok()?;
        reader
            .SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &out_type)
            .ok()?;

        let mut sample: Option<IMFSample> = None;
        for _ in 0..8 {
            let mut flags = 0u32;
            let mut ts = 0i64;
            reader
                .ReadSample(
                    MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut ts),
                    Some(&mut sample),
                )
                .ok()?;
            if sample.is_some() {
                break;
            }
        }
        let sample = sample?;

        let cur_mt = reader
            .GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32)
            .ok()?;
        let packed = cur_mt.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
        let width = ((packed >> 32) as u32).max(2);
        let height = ((packed & 0xFFFF_FFFF) as u32).max(2);

        let buffer = sample.ConvertToContiguousBuffer().ok()?;

        if let Ok(buf2d) = buffer.cast::<IMF2DBuffer>() {
            let mut scan0 = std::ptr::null_mut();
            let mut pitch = 0i32;
            if buf2d.Lock2D(&mut scan0, &mut pitch).is_ok() {
                let res = if !scan0.is_null() && pitch != 0 {
                    Some(resample_cover_16_9_from_ptr(
                        scan0,
                        width,
                        height,
                        pitch as isize,
                        true,
                        THUMB_TARGET_W,
                        THUMB_TARGET_H,
                    ))
                } else {
                    None
                };
                let _ = buf2d.Unlock2D();
                if res.is_some() {
                    return res;
                }
            }
        }

        let mut ptr = std::ptr::null_mut();
        let mut cur_len = 0u32;
        if buffer.Lock(&mut ptr, None, Some(&mut cur_len)).is_ok() {
            let stride = (width * 4) as isize;
            let needed = (width as usize)
                .saturating_mul(height as usize)
                .saturating_mul(4);
            let res = if !ptr.is_null() && (cur_len as usize) >= needed {
                Some(resample_cover_16_9_from_ptr(
                    ptr,
                    width,
                    height,
                    stride,
                    true,
                    THUMB_TARGET_W,
                    THUMB_TARGET_H,
                ))
            } else {
                None
            };
            let _ = buffer.Unlock();
            return res;
        }
        None
    }
}

/// Returns the effective pixel dimensions remaining after center-cropping `(w, h)` to 16:9.
fn cover_16_9_source_dims(w: u32, h: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (0, 0);
    }
    let wf = w as f32;
    let hf = h as f32;
    let target_ar = THUMB_TARGET_W as f32 / THUMB_TARGET_H as f32;
    if wf / hf > target_ar {
        let cw = (hf * target_ar).round().clamp(1.0, wf) as u32;
        (cw, h)
    } else {
        let ch = (wf / target_ar).round().clamp(1.0, hf) as u32;
        (w, ch)
    }
}

/// Safe slice wrapper around `resample_cover_16_9_from_ptr`.
fn resample_cover_16_9_bgra(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    pitch: isize,
    force_opaque_alpha: bool,
    max_w: u32,
    max_h: u32,
) -> (u32, u32, Vec<u8>) {
    let min_bytes = (src_h as usize).saturating_mul(pitch.unsigned_abs());
    if src_w == 0 || src_h == 0 || src.len() < min_bytes {
        return (1, 1, vec![0, 0, 0, 255]);
    }
    unsafe {
        resample_cover_16_9_from_ptr(
            src.as_ptr(),
            src_w,
            src_h,
            pitch,
            force_opaque_alpha,
            max_w,
            max_h,
        )
    }
}

#[derive(Clone, Copy)]
struct BoxSpanX {
    left_ix: u32,
    left_w: f32,
    mid_start: u32,
    mid_end: u32,
    right_ix: u32,
    right_w: f32,
    w_sum: f32,
}

fn build_box_spans_x(crop_x0: f32, scale_x: f32, sw: u32, dst_w: u32) -> Vec<BoxSpanX> {
    let mut spans = Vec::with_capacity(dst_w as usize);
    for dx in 0..dst_w {
        let sx0 = crop_x0 + dx as f32 * scale_x;
        let sx1 = (crop_x0 + (dx + 1) as f32 * scale_x).min(sw as f32);
        let ix0 = (sx0.floor() as u32).min(sw - 1);
        let ix1 = ((sx1.ceil() as u32).saturating_sub(1)).clamp(ix0, sw - 1);

        if ix0 == ix1 {
            let wx = (((ix0 + 1) as f32).min(sx1) - (ix0 as f32).max(sx0)).max(0.0);
            if wx >= 0.999_999 {
                spans.push(BoxSpanX {
                    left_ix: ix0,
                    left_w: 0.0,
                    mid_start: ix0,
                    mid_end: ix0 + 1,
                    right_ix: ix0,
                    right_w: 0.0,
                    w_sum: 1.0,
                });
            } else {
                spans.push(BoxSpanX {
                    left_ix: ix0,
                    left_w: wx,
                    mid_start: 0,
                    mid_end: 0,
                    right_ix: ix0,
                    right_w: 0.0,
                    w_sum: wx,
                });
            }
            continue;
        }

        let wl = (((ix0 + 1) as f32).min(sx1) - (ix0 as f32).max(sx0)).max(0.0);
        let (left_w, mid_start) = if wl >= 0.999_999 {
            (0.0, ix0)
        } else {
            (wl, ix0 + 1)
        };

        let wr = (((ix1 + 1) as f32).min(sx1) - (ix1 as f32).max(sx0)).max(0.0);
        let (right_w, mid_end) = if wr >= 0.999_999 {
            (0.0, ix1 + 1)
        } else {
            (wr, ix1)
        };

        let w_sum = left_w + (mid_end.saturating_sub(mid_start)) as f32 + right_w;
        spans.push(BoxSpanX {
            left_ix: ix0,
            left_w,
            mid_start,
            mid_end,
            right_ix: ix1,
            right_w,
            w_sum,
        });
    }
    spans
}

/// Scalar separable row-major box-filter accumulator (used on pre-AVX2 CPUs and as test oracle).
unsafe fn accumulate_row_scalar(
    row_ptr: *const u8,
    wy: f32,
    spans: &[BoxSpanX],
    acc: &mut [[f32; 4]],
    force_opaque_alpha: bool,
) {
    for (span, dst_acc) in spans.iter().zip(acc.iter_mut()) {
        let mut sb = 0u32;
        let mut sg = 0u32;
        let mut sr = 0u32;
        let mut sa = 0u32;

        let mut ix = span.mid_start as usize;
        let mid_end = span.mid_end as usize;
        while ix < mid_end {
            let px = row_ptr.add(ix * 4);
            sb += *px as u32;
            sg += *px.add(1) as u32;
            sr += *px.add(2) as u32;
            if !force_opaque_alpha {
                sa += *px.add(3) as u32;
            }
            ix += 1;
        }

        let mut fb = sb as f32;
        let mut fg = sg as f32;
        let mut fr = sr as f32;
        let mut fa = sa as f32;

        if span.left_w > 0.0 {
            let px = row_ptr.add(span.left_ix as usize * 4);
            let w = span.left_w;
            fb += *px as f32 * w;
            fg += *px.add(1) as f32 * w;
            fr += *px.add(2) as f32 * w;
            if !force_opaque_alpha {
                fa += *px.add(3) as f32 * w;
            }
        }
        if span.right_w > 0.0 {
            let px = row_ptr.add(span.right_ix as usize * 4);
            let w = span.right_w;
            fb += *px as f32 * w;
            fg += *px.add(1) as f32 * w;
            fr += *px.add(2) as f32 * w;
            if !force_opaque_alpha {
                fa += *px.add(3) as f32 * w;
            }
        }

        dst_acc[0] += fb * wy;
        dst_acc[1] += fg * wy;
        dst_acc[2] += fr * wy;
        if !force_opaque_alpha {
            dst_acc[3] += fa * wy;
        }
    }
}

/// Runtime-dispatched AVX2 SIMD separable row-major box-filter accumulator.
/// Processes 8 BGRA pixels (32 bytes) per iteration in integer `u16`/`u32` lanes with
/// sequential row reads (zero power-of-2 L1d stride aliasing on 4K/DCI-4K frames).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn accumulate_row_avx2(
    row_ptr: *const u8,
    wy: f32,
    spans: &[BoxSpanX],
    acc: &mut [[f32; 4]],
) {
    use std::arch::x86_64::*;

    let zero256 = _mm256_setzero_si256();
    let zero128 = _mm_setzero_si128();
    let wy_v = _mm_set1_ps(wy);

    for (span, dst_acc) in spans.iter().zip(acc.iter_mut()) {
        let mut ix = span.mid_start as usize;
        let mid_end = span.mid_end as usize;
        let mut sum32 = zero128;

        // 8 BGRA pixels (32 bytes) per AVX2 step — hits directly on 4K/8K -> 480x270.
        if mid_end.saturating_sub(ix) >= 8 {
            let mut acc16 = zero256;
            let mut chunks = 0u32;
            while ix + 8 <= mid_end {
                let v = _mm256_loadu_si256(row_ptr.add(ix * 4) as *const __m256i);
                let lo16 = _mm256_unpacklo_epi8(v, zero256);
                let hi16 = _mm256_unpackhi_epi8(v, zero256);
                acc16 = _mm256_add_epi16(acc16, _mm256_add_epi16(lo16, hi16));
                ix += 8;
                chunks += 1;
                if chunks == 64 {
                    // Flush before u16 wrap (64 * 2 * 255 * 2 = 65280 <= 65535).
                    let s128 = _mm_add_epi16(
                        _mm256_castsi256_si128(acc16),
                        _mm256_extracti128_si256::<1>(acc16),
                    );
                    let lo32 = _mm_cvtepu16_epi32(s128);
                    let hi32 = _mm_cvtepu16_epi32(_mm_srli_si128::<8>(s128));
                    sum32 = _mm_add_epi32(sum32, _mm_add_epi32(lo32, hi32));
                    acc16 = zero256;
                    chunks = 0;
                }
            }
            if chunks > 0 {
                let s128 = _mm_add_epi16(
                    _mm256_castsi256_si128(acc16),
                    _mm256_extracti128_si256::<1>(acc16),
                );
                let lo32 = _mm_cvtepu16_epi32(s128);
                let hi32 = _mm_cvtepu16_epi32(_mm_srli_si128::<8>(s128));
                sum32 = _mm_add_epi32(sum32, _mm_add_epi32(lo32, hi32));
            }
        }

        // 4 BGRA pixels (16 bytes) SIMD step — hits directly on 1080p/1440p -> 480x270.
        if ix + 4 <= mid_end {
            let v128 = _mm_loadu_si128(row_ptr.add(ix * 4) as *const __m128i);
            let lo16 = _mm_unpacklo_epi8(v128, zero128);
            let hi16 = _mm_unpackhi_epi8(v128, zero128);
            let s16 = _mm_add_epi16(lo16, hi16);
            let lo32 = _mm_cvtepu16_epi32(s16);
            let hi32 = _mm_cvtepu16_epi32(_mm_srli_si128::<8>(s16));
            sum32 = _mm_add_epi32(sum32, _mm_add_epi32(lo32, hi32));
            ix += 4;
        }

        // 0..3 remaining interior pixels (exact 4-byte reads, never over-reads row end).
        while ix < mid_end {
            let px_i32 = (row_ptr.add(ix * 4) as *const i32).read_unaligned();
            let px32 = _mm_cvtepu8_epi32(_mm_cvtsi32_si128(px_i32));
            sum32 = _mm_add_epi32(sum32, px32);
            ix += 1;
        }

        let mut row_sum = _mm_cvtepi32_ps(sum32);

        if span.left_w > 0.0 {
            let px_i32 = (row_ptr.add(span.left_ix as usize * 4) as *const i32).read_unaligned();
            let px_f = _mm_cvtepi32_ps(_mm_cvtepu8_epi32(_mm_cvtsi32_si128(px_i32)));
            row_sum = _mm_add_ps(row_sum, _mm_mul_ps(px_f, _mm_set1_ps(span.left_w)));
        }
        if span.right_w > 0.0 {
            let px_i32 = (row_ptr.add(span.right_ix as usize * 4) as *const i32).read_unaligned();
            let px_f = _mm_cvtepi32_ps(_mm_cvtepu8_epi32(_mm_cvtsi32_si128(px_i32)));
            row_sum = _mm_add_ps(row_sum, _mm_mul_ps(px_f, _mm_set1_ps(span.right_w)));
        }

        let cur = _mm_loadu_ps(dst_acc.as_ptr());
        let next = _mm_add_ps(cur, _mm_mul_ps(row_sum, wy_v));
        _mm_storeu_ps(dst_acc.as_mut_ptr(), next);
    }
}

/// Center-crops `(src_w, src_h)` to 16:9 and resamples into `<= (max_w, max_h)` using a true
/// separable area-average (box) filter (exact fractional edge weighting, never upscaling small
/// inputs on CPU). Automatically dispatches to the runtime-detected AVX2 SIMD path on x86_64
/// CPUs while retaining a 100% portable scalar fallback for older processors.
unsafe fn resample_cover_16_9_from_ptr(
    scan0: *const u8,
    src_w: u32,
    src_h: u32,
    pitch: isize,
    force_opaque_alpha: bool,
    max_w: u32,
    max_h: u32,
) -> (u32, u32, Vec<u8>) {
    #[cfg(target_arch = "x86_64")]
    let use_avx2 = std::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    let use_avx2 = false;

    resample_cover_16_9_impl(
        scan0,
        src_w,
        src_h,
        pitch,
        force_opaque_alpha,
        max_w,
        max_h,
        use_avx2,
    )
}

#[allow(clippy::too_many_arguments)]
unsafe fn resample_cover_16_9_impl(
    scan0: *const u8,
    src_w: u32,
    src_h: u32,
    pitch: isize,
    force_opaque_alpha: bool,
    max_w: u32,
    max_h: u32,
    use_avx2: bool,
) -> (u32, u32, Vec<u8>) {
    let sw = src_w.max(1);
    let sh = src_h.max(1);
    let (crop_w, crop_h) = cover_16_9_source_dims(sw, sh);
    let crop_x0 = ((sw - crop_w) / 2) as f32;
    let crop_y0 = ((sh - crop_h) / 2) as f32;

    // Never upscale small inputs on CPU — let Direct2D HIGH_QUALITY_CUBIC handle upscaling.
    let (dst_w, dst_h) = if crop_w > max_w || crop_h > max_h {
        let scale = (max_w as f32 / crop_w as f32).min(max_h as f32 / crop_h as f32);
        (
            ((crop_w as f32 * scale).round() as u32).clamp(1, max_w),
            ((crop_h as f32 * scale).round() as u32).clamp(1, max_h),
        )
    } else {
        (crop_w.max(1), crop_h.max(1))
    };

    let mut out = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
    let scale_x = crop_w as f32 / dst_w as f32;
    let scale_y = crop_h as f32 / dst_h as f32;

    let spans = build_box_spans_x(crop_x0, scale_x, sw, dst_w);
    // L1d-resident single-row accumulator (~7.6 KB for dst_w = 480).
    let mut row_acc = vec![[0.0f32; 4]; dst_w as usize];

    for dy in 0..dst_h {
        let sy0 = crop_y0 + dy as f32 * scale_y;
        let sy1 = (crop_y0 + (dy + 1) as f32 * scale_y).min(sh as f32);
        let iy0 = (sy0.floor() as u32).min(sh - 1);
        let iy1 = ((sy1.ceil() as u32).saturating_sub(1)).clamp(iy0, sh - 1);

        row_acc.fill([0.0; 4]);
        let mut wy_sum = 0.0f32;

        for iy in iy0..=iy1 {
            let wy = ((iy + 1) as f32).min(sy1) - (iy as f32).max(sy0);
            if wy <= 0.0 {
                continue;
            }
            wy_sum += wy;
            let row_ptr = scan0.offset(iy as isize * pitch);
            #[cfg(target_arch = "x86_64")]
            if use_avx2 {
                accumulate_row_avx2(row_ptr, wy, &spans, &mut row_acc);
                continue;
            }
            #[cfg(not(target_arch = "x86_64"))]
            let _ = use_avx2;
            accumulate_row_scalar(row_ptr, wy, &spans, &mut row_acc, force_opaque_alpha);
        }

        let row_out_base = dy as usize * dst_w as usize * 4;
        for (dx, (span, acc)) in spans.iter().zip(row_acc.iter()).enumerate() {
            let total_w = span.w_sum * wy_sum;
            let inv = if total_w > 0.0 { 1.0 / total_w } else { 0.0 };
            let di = row_out_base + dx * 4;
            out[di] = (acc[0] * inv).round().clamp(0.0, 255.0) as u8;
            out[di + 1] = (acc[1] * inv).round().clamp(0.0, 255.0) as u8;
            out[di + 2] = (acc[2] * inv).round().clamp(0.0, 255.0) as u8;
            out[di + 3] = if force_opaque_alpha {
                255
            } else {
                (acc[3] * inv).round().clamp(0.0, 255.0) as u8
            };
        }
    }

    (dst_w, dst_h, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnail_requests_are_bounded_and_failed_or_stale_work_releases_slots() {
        let (req_tx, req_rx) = mpsc::channel();
        let (res_tx, res_rx) = mpsc::channel();
        let mut loader = ThumbnailLoader::with_channels(req_tx, res_rx);
        for i in 0..256 {
            assert!(loader.request(&format!("Video{i}.mp4")));
            assert!(loader.request(&format!("video{i}.mp4")));
        }
        let pending: Vec<_> = req_rx.try_iter().collect();
        assert_eq!(pending.len(), MAX_THUMB_IN_FLIGHT);
        assert_eq!(pending[1], "Video1.mp4");

        // The first video remains on screen. Discard all others on completion.
        loader.begin_frame(|_, _, _, _| unreachable!());
        loader.request("Video0.mp4");
        for (i, path) in pending.into_iter().enumerate() {
            let pixels = (i != 0).then(|| (1, 1, vec![255; 4]));
            res_tx.send((path, pixels)).unwrap();
        }
        loader.begin_frame(|_, _, _, _| panic!("uploaded a stale image"));
        assert!(!loader.request("video0.mp4"));
        assert!(loader.request("Video0_720p.mp4"));
        assert!(loader.request("Video1.mp4"));
        assert_eq!(req_rx.try_recv().unwrap(), "Video0_720p.mp4");
        assert_eq!(req_rx.try_recv().unwrap(), "Video1.mp4");

        // A removed path must be requestable again after its old decode completes.
        loader.prune(&[]);
        res_tx.send(("Video1.mp4".into(), Some((1, 1, vec![1; 4])))).unwrap();
        loader.begin_frame(|_, _, _, _| panic!("uploaded a removed video"));
        assert!(loader.request("Video1.mp4"));
        assert_eq!(req_rx.try_recv().unwrap(), "Video1.mp4");
    }

    #[test]
    fn large_viewport_stays_resident_and_evicted_thumbnails_can_reload() {
        let (req_tx, req_rx) = mpsc::channel();
        let (res_tx, res_rx) = mpsc::channel();
        let mut loader = ThumbnailLoader::with_channels(req_tx, res_rx);
        let count = WARM_THUMB_COUNT + 5;
        let mut uploads = 0;
        for _ in 0..=count.div_ceil(MAX_THUMB_IN_FLIGHT) {
            loader.begin_frame(|_, w, h, pixels| {
                assert_eq!((w, h, pixels), (1, 1, &[1, 2, 3, 255][..]));
                uploads += 1;
                true
            });
            for i in 0..count {
                loader.request(&format!("{i}.mp4"));
            }
            assert!(loader.finish_frame().is_empty());
            for path in req_rx.try_iter() {
                res_tx.send((path, Some((1, 1, vec![1, 2, 3, 255])))).unwrap();
            }
        }
        assert_eq!(uploads, count);
        assert!(loader.in_flight.is_empty());
        loader.begin_frame(|_, _, _, _| unreachable!());
        loader.request("1.mp4");
        let evicted = loader.finish_frame();
        assert_eq!(evicted.len(), count - 1);
        assert!(!evicted.iter().any(|key| key == "1.mp4"));
        loader.request("0.mp4");
        assert_eq!(req_rx.try_recv().unwrap(), "0.mp4");
    }

    #[test]
    fn shell_quality_gate_rejects_low_res_cache_and_portrait_crush() {
        // 16:9 1024x576 Shell cache easily passes the sharpness gate
        let (cw_hd, ch_hd) = cover_16_9_source_dims(1024, 576);
        assert!(cw_hd >= SHELL_MIN_COVER_W && ch_hd >= SHELL_MIN_COVER_H);

        // Explorer 96px or 256px cached buckets are rejected -> trigger MF high-res fallback
        let (cw_96, ch_96) = cover_16_9_source_dims(96, 54);
        assert!(cw_96 < SHELL_MIN_COVER_W || ch_96 < SHELL_MIN_COVER_H);
        let (cw_256, ch_256) = cover_16_9_source_dims(256, 144);
        assert!(cw_256 < SHELL_MIN_COVER_W || ch_256 < SHELL_MIN_COVER_H);

        // Portrait 9:16 cached inside 320px box (180x320) crops to 180x101 -> rejected
        let (cw_port, ch_port) = cover_16_9_source_dims(180, 320);
        assert!(cw_port < SHELL_MIN_COVER_W || ch_port < SHELL_MIN_COVER_H);
    }

    #[test]
    fn area_average_box_filter_averages_checkerboard_cleanly() {
        // 4x2 checkerboard (black 0 and white 255 alternating) downscaled 2x -> exact mid-gray 128
        let mut src = vec![0u8; 4 * 2 * 4];
        for y in 0..2 {
            for x in 0..4 {
                let v = if (x + y) % 2 == 0 { 0u8 } else { 255u8 };
                let i = (y * 4 + x) * 4;
                src[i] = v;
                src[i + 1] = v;
                src[i + 2] = v;
                src[i + 3] = 0; // force_opaque_alpha must turn BGRX 0 into 255
            }
        }
        let (dw, dh, out) = resample_cover_16_9_bgra(&src, 4, 2, 16, true, 2, 1);
        assert_eq!((dw, dh), (2, 1));
        for px in out.as_chunks::<4>().0 {
            assert!((127..=128).contains(&px[0]), "expected ~128, got {}", px[0]);
            assert!((127..=128).contains(&px[1]), "expected ~128, got {}", px[1]);
            assert!((127..=128).contains(&px[2]), "expected ~128, got {}", px[2]);
            assert_eq!(px[3], 255);
        }
    }

    /// Brute-force 2D box-filter reference oracle for verifying AVX2 & separable scalar equivalence.
    fn brute_force_box_reference(
        src: &[u8],
        src_w: u32,
        src_h: u32,
        force_opaque_alpha: bool,
        max_w: u32,
        max_h: u32,
    ) -> (u32, u32, Vec<u8>) {
        let sw = src_w.max(1);
        let sh = src_h.max(1);
        let (crop_w, crop_h) = cover_16_9_source_dims(sw, sh);
        let crop_x0 = ((sw - crop_w) / 2) as f32;
        let crop_y0 = ((sh - crop_h) / 2) as f32;
        let (dst_w, dst_h) = if crop_w > max_w || crop_h > max_h {
            let scale = (max_w as f32 / crop_w as f32).min(max_h as f32 / crop_h as f32);
            (
                ((crop_w as f32 * scale).round() as u32).clamp(1, max_w),
                ((crop_h as f32 * scale).round() as u32).clamp(1, max_h),
            )
        } else {
            (crop_w.max(1), crop_h.max(1))
        };
        let mut out = vec![0u8; (dst_w * dst_h * 4) as usize];
        let scale_x = crop_w as f32 / dst_w as f32;
        let scale_y = crop_h as f32 / dst_h as f32;
        let stride = (sw * 4) as usize;

        for dy in 0..dst_h {
            let sy0 = crop_y0 + dy as f32 * scale_y;
            let sy1 = (crop_y0 + (dy + 1) as f32 * scale_y).min(sh as f32);
            let iy0 = (sy0.floor() as u32).min(sh - 1);
            let iy1 = ((sy1.ceil() as u32).saturating_sub(1)).clamp(iy0, sh - 1);
            for dx in 0..dst_w {
                let sx0 = crop_x0 + dx as f32 * scale_x;
                let sx1 = (crop_x0 + (dx + 1) as f32 * scale_x).min(sw as f32);
                let ix0 = (sx0.floor() as u32).min(sw - 1);
                let ix1 = ((sx1.ceil() as u32).saturating_sub(1)).clamp(ix0, sw - 1);
                let (mut b, mut g, mut r, mut a, mut ws) = (0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64);
                for iy in iy0..=iy1 {
                    let wy = (((iy + 1) as f32).min(sy1) - (iy as f32).max(sy0)) as f64;
                    if wy <= 0.0 {
                        continue;
                    }
                    for ix in ix0..=ix1 {
                        let wx = (((ix + 1) as f32).min(sx1) - (ix as f32).max(sx0)) as f64;
                        if wx <= 0.0 {
                            continue;
                        }
                        let w = wx * wy;
                        let off = iy as usize * stride + ix as usize * 4;
                        b += src[off] as f64 * w;
                        g += src[off + 1] as f64 * w;
                        r += src[off + 2] as f64 * w;
                        a += src[off + 3] as f64 * w;
                        ws += w;
                    }
                }
                let inv = if ws > 0.0 { 1.0 / ws } else { 0.0 };
                let di = ((dy * dst_w + dx) * 4) as usize;
                out[di] = (b * inv).round().clamp(0.0, 255.0) as u8;
                out[di + 1] = (g * inv).round().clamp(0.0, 255.0) as u8;
                out[di + 2] = (r * inv).round().clamp(0.0, 255.0) as u8;
                out[di + 3] = if force_opaque_alpha {
                    255
                } else {
                    (a * inv).round().clamp(0.0, 255.0) as u8
                };
            }
        }
        (dst_w, dst_h, out)
    }

    #[test]
    fn avx2_and_scalar_box_filter_match_reference_across_ratios_and_negative_pitch() {
        let cases: &[(u32, u32, u32, u32, bool)] = &[
            // 8x8 exact integer box (same ratio as 4K 3840x2160 -> 480x270)
            (512, 288, 64, 36, true),
            // 4x4 exact integer box (same ratio as 1080p 1920x1080 -> 480x270)
            (256, 144, 64, 36, false),
            // Fractional 5.333x (same ratio as 1440p 2560x1440 -> 480x270)
            (320, 180, 60, 34, true),
            // Ultrawide 21:9 horizontal center-crop + fractional box + alpha preservation
            (420, 180, 80, 45, false),
            // 1:1 passthrough (single-pixel spans)
            (64, 36, 480, 270, false),
        ];

        for &(w, h, max_w, max_h, opaque) in cases {
            let mut src = vec![0u8; (w * h * 4) as usize];
            for y in 0..h {
                for x in 0..w {
                    let i = ((y * w + x) * 4) as usize;
                    src[i] = ((x * 7 + y * 13) & 0xFF) as u8;
                    src[i + 1] = ((x * 19 + y * 5 + 41) & 0xFF) as u8;
                    src[i + 2] = ((x * 3 + y * 29 + 113) & 0xFF) as u8;
                    src[i + 3] = ((x * 11 + y * 17 + 7) & 0xFF) as u8;
                }
            }

            let (rw, rh, ref_out) = brute_force_box_reference(&src, w, h, opaque, max_w, max_h);
            let stride = (w * 4) as isize;
            let (sw, sh, scalar_out) = unsafe {
                resample_cover_16_9_impl(src.as_ptr(), w, h, stride, opaque, max_w, max_h, false)
            };
            assert_eq!((sw, sh), (rw, rh));
            for (idx, (&a, &b)) in scalar_out.iter().zip(ref_out.iter()).enumerate() {
                assert!(
                    a.abs_diff(b) <= 1,
                    "scalar mismatch for {w}x{h}->{max_w}x{max_h} at byte {idx}: {a} vs {b}"
                );
            }

            #[cfg(target_arch = "x86_64")]
            if std::is_x86_feature_detected!("avx2") {
                let (aw, ah, avx_out) = unsafe {
                    resample_cover_16_9_impl(src.as_ptr(), w, h, stride, opaque, max_w, max_h, true)
                };
                assert_eq!((aw, ah), (rw, rh));
                // AVX2 must match separable scalar bit-for-bit or <= 1 LSB vs double-precision oracle
                for (idx, (&a, &b)) in avx_out.iter().zip(ref_out.iter()).enumerate() {
                    assert!(
                        a.abs_diff(b) <= 1,
                        "avx2 mismatch for {w}x{h}->{max_w}x{max_h} at byte {idx}: {a} vs {b}"
                    );
                }
                assert_eq!(
                    avx_out, scalar_out,
                    "avx2 and separable scalar must agree identically for {w}x{h}"
                );

                // Negative pitch (bottom-up IMF2DBuffer::Lock2D scanline layout)
                let mut flipped = vec![0u8; src.len()];
                let row_bytes = (w * 4) as usize;
                for y in 0..h as usize {
                    let dst_y = h as usize - 1 - y;
                    flipped[dst_y * row_bytes..(dst_y + 1) * row_bytes]
                        .copy_from_slice(&src[y * row_bytes..(y + 1) * row_bytes]);
                }
                let scan0_bottom = unsafe { flipped.as_ptr().add((h as usize - 1) * row_bytes) };
                let (nw, nh, neg_out) = unsafe {
                    resample_cover_16_9_impl(
                        scan0_bottom,
                        w,
                        h,
                        -stride,
                        opaque,
                        max_w,
                        max_h,
                        true,
                    )
                };
                assert_eq!((nw, nh), (rw, rh));
                assert_eq!(neg_out, avx_out, "negative pitch must match top-down output");
            }
        }
    }

    #[test]
    fn disk_thumbnail_cache_roundtrips_and_rejects_corrupt_files() {
        let dir = std::env::temp_dir().join(format!(
            "tinyflow_thumb_cache_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let p = dir.join("thumb_0000000000000001.tfth");
        let bgra: Vec<u8> = vec![
            10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255,
        ];
        save_cached_thumbnail_to(&p, 2, 2, &bgra).unwrap();
        let loaded = load_cached_thumbnail_from(&p).expect("cache hit");
        assert_eq!(loaded, (2, 2, bgra));

        // Corrupt magic must cleanly return None
        fs::write(&p, b"BADMAGIC12345678").unwrap();
        assert!(load_cached_thumbnail_from(&p).is_none());

        // LRU pruning keeps newest entries + keep_path
        let keep = dir.join("thumb_0000000000000004.tfth");
        for i in 0..5u32 {
            let tp = dir.join(format!("thumb_{i:016x}.tfth"));
            fs::write(&tp, vec![0u8; 64]).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        prune_thumb_cache(&dir, &keep, 3, 1024 * 1024);
        let remaining = fs::read_dir(&dir).unwrap().flatten().count();
        assert_eq!(remaining, 3);
        assert!(keep.exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
