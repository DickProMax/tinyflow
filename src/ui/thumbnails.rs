use std::collections::HashSet;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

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

pub struct ThumbnailImage {
    pub path: String,
    pub width: u32,
    pub height: u32,
    /// Premultiplied BGRA pixel bytes ready for ID2D1DeviceContext::CreateBitmap.
    pub bgra: Vec<u8>,
}

/// Asynchronous sharp video thumbnail extractor:
/// 1. Fast path: asks Windows Shell for a high-res (640px) cached thumbnail.
/// 2. Quality gate: if Shell returns a low-res cached bucket (96px/256px) or fails, decodes
///    a native video frame directly via Windows Media Foundation (zero external dependencies).
/// 3. Downscales with a true area-average (box) filter to crisp 16:9 480x270 BGRA.
pub struct ThumbnailLoader {
    req_tx: Sender<String>,
    res_rx: Receiver<ThumbnailImage>,
    requested: HashSet<String>,
}

impl ThumbnailLoader {
    pub fn new(notify_hwnd: HWND) -> Self {
        let (req_tx, req_rx) = mpsc::channel::<String>();
        let (res_tx, res_rx) = mpsc::channel::<ThumbnailImage>();
        let hwnd_raw = notify_hwnd.0 as isize;

        thread::Builder::new()
            .name("tinyflow-thumbs".to_string())
            .spawn(move || {
                let com_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
                let mut mf_started = false;

                while let Ok(path) = req_rx.recv() {
                    if let Some((w, h, bgra)) = extract_sharp_thumbnail(&path, &mut mf_started) {
                        let _ = res_tx.send(ThumbnailImage {
                            path,
                            width: w,
                            height: h,
                            bgra,
                        });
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

        Self {
            req_tx,
            res_rx,
            requested: HashSet::new(),
        }
    }

    pub fn request(&mut self, path: &str) {
        if path.is_empty() {
            return;
        }
        let key = path.to_ascii_lowercase();
        if self.requested.contains(&key) {
            return;
        }
        self.requested.insert(key);
        let _ = self.req_tx.send(path.to_string());
    }

    pub fn prune(&mut self, keep_paths: &[String]) {
        let keep_lower: HashSet<String> = keep_paths
            .iter()
            .map(|p| p.to_ascii_lowercase())
            .collect();
        self.requested.retain(|k| keep_lower.contains(k));
    }

    pub fn poll_ready(&mut self) -> Vec<ThumbnailImage> {
        let mut ready = Vec::new();
        while let Ok(img) = self.res_rx.try_recv() {
            ready.push(img);
        }
        ready
    }
}

fn extract_sharp_thumbnail(path: &str, mf_started: &mut bool) -> Option<(u32, u32, Vec<u8>)> {
    // 1. Try Windows Shell high-res thumbnail first (instant when Explorer already cached 1024px).
    let shell_thumb = extract_shell_thumbnail(path, SHELL_REQUEST_SIDE, SHELL_REQUEST_SIDE);
    if let Some((sw, sh, ref s_bgra)) = shell_thumb {
        let (cw, ch) = cover_16_9_source_dims(sw, sh);
        if cw >= SHELL_MIN_COVER_W && ch >= SHELL_MIN_COVER_H {
            return Some(resample_cover_16_9_bgra(
                s_bgra,
                sw,
                sh,
                (sw * 4) as isize,
                false,
                THUMB_TARGET_W,
                THUMB_TARGET_H,
            ));
        }
    }

    // 2. Shell thumbnail was missing or came from a blurry low-res Explorer cache tier (96px/256px)
    //    or severely cropped portrait/ultrawide thumbnail -> decode a native frame directly via MF.
    if let Some(mf_thumb) = extract_mf_thumbnail(path, mf_started) {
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
    for chunk in data.chunks_exact(4) {
        if chunk[3] != 0 {
            any_alpha = true;
            break;
        }
    }
    if !any_alpha {
        for chunk in data.chunks_exact_mut(4) {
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

/// Center-crops `(src_w, src_h)` to 16:9 and resamples into `<= (max_w, max_h)` using a true
/// area-average (box) filter for downscaling (with exact fractional edge weighting) and bilinear
/// filtering when source is smaller than the cap (never upscaling small thumbnails on CPU).
unsafe fn resample_cover_16_9_from_ptr(
    scan0: *const u8,
    src_w: u32,
    src_h: u32,
    pitch: isize,
    force_opaque_alpha: bool,
    max_w: u32,
    max_h: u32,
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

            let mut acc_b = 0.0f32;
            let mut acc_g = 0.0f32;
            let mut acc_r = 0.0f32;
            let mut acc_a = 0.0f32;
            let mut w_sum = 0.0f32;

            for iy in iy0..=iy1 {
                let wy = ((iy + 1) as f32).min(sy1) - (iy as f32).max(sy0);
                if wy <= 0.0 {
                    continue;
                }
                let row_ptr = scan0.offset(iy as isize * pitch);
                for ix in ix0..=ix1 {
                    let wx = ((ix + 1) as f32).min(sx1) - (ix as f32).max(sx0);
                    if wx <= 0.0 {
                        continue;
                    }
                    let weight = wx * wy;
                    let px = row_ptr.add(ix as usize * 4);
                    acc_b += *px as f32 * weight;
                    acc_g += *px.add(1) as f32 * weight;
                    acc_r += *px.add(2) as f32 * weight;
                    if !force_opaque_alpha {
                        acc_a += *px.add(3) as f32 * weight;
                    }
                    w_sum += weight;
                }
            }

            let inv = if w_sum > 0.0 { 1.0 / w_sum } else { 0.0 };
            let di = (dy as usize * dst_w as usize + dx as usize) * 4;
            out[di] = (acc_b * inv).round().clamp(0.0, 255.0) as u8;
            out[di + 1] = (acc_g * inv).round().clamp(0.0, 255.0) as u8;
            out[di + 2] = (acc_r * inv).round().clamp(0.0, 255.0) as u8;
            out[di + 3] = if force_opaque_alpha {
                255
            } else {
                (acc_a * inv).round().clamp(0.0, 255.0) as u8
            };
        }
    }

    (dst_w, dst_h, out)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        for px in out.chunks_exact(4) {
            assert!((127..=128).contains(&px[0]), "expected ~128, got {}", px[0]);
            assert!((127..=128).contains(&px[1]), "expected ~128, got {}", px[1]);
            assert!((127..=128).contains(&px[2]), "expected ~128, got {}", px[2]);
            assert_eq!(px[3], 255);
        }
    }
}
