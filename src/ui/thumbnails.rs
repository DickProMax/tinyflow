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
    MFSTARTUP_LITE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_MT_VIDEO_ROTATION,
    MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING,
    MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{
    IShellItem, IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK,
    SIIGBF_THUMBNAILONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const WM_THUMBNAIL_READY: u32 = WM_APP + 40;

pub struct ThumbnailImage {
    pub path: String,
    pub width: u32,
    pub height: u32,
    /// Premultiplied BGRA pixel bytes ready for ID2D1DeviceContext::CreateBitmap.
    pub bgra: Vec<u8>,
}

/// Asynchronous Windows Shell video thumbnail extractor (zero decoding code needed).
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
                let mf_ok = unsafe {
                    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                    MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok()
                };
                while let Ok(path) = req_rx.recv() {
                    if let Some((w, h, bgra)) = extract_video_thumbnail(&path, 320, 180, mf_ok) {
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
                unsafe {
                    if mf_ok {
                        let _ = MFShutdown();
                    }
                    CoUninitialize();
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

/// Extracts a real video poster frame:
/// 1. Fast Windows Shell thumbnail cache (`SIIGBF_THUMBNAILONLY`)
/// 2. Media Foundation frame-0 decode (essential for `.mov` / `.mkv` / `.webm` where Explorer has no thumbnailer)
/// 3. Shell file icon fallback if both fail.
fn extract_video_thumbnail(
    path: &str,
    max_w: i32,
    max_h: i32,
    mf_ready: bool,
) -> Option<(u32, u32, Vec<u8>)> {
    // Native Windows WIC poster frame for GIF / animated WebP (instant, exact frame 0).
    if crate::player::probe::is_wic_animation_file(std::path::Path::new(path)) {
        if let Some(pixels) =
            crate::player::gif_decoder::extract_wic_thumbnail(path, max_w as u32, max_h as u32)
        {
            return Some(pixels);
        }
    }

    unsafe {
        let hpath = HSTRING::from(path);
        let size = SIZE {
            cx: max_w,
            cy: max_h,
        };
        let factory = SHCreateItemFromParsingName::<_, _, IShellItem>(&hpath, None)
            .ok()
            .and_then(|item| item.cast::<IShellItemImageFactory>().ok());

        if let Some(ref fac) = factory {
            if let Ok(hbmp) = fac.GetImage(size, SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK) {
                let pixels = hbitmap_to_bgra(hbmp);
                let _ = DeleteObject(hbmp);
                if pixels.is_some() {
                    return pixels;
                }
            }
        }

        if mf_ready {
            if let Some(pixels) = extract_mf_thumbnail(path, max_w as u32, max_h as u32) {
                return Some(pixels);
            }
        }

        if let Some(ref fac) = factory {
            if let Ok(hbmp) = fac.GetImage(size, SIIGBF_BIGGERSIZEOK) {
                let pixels = hbitmap_to_bgra(hbmp);
                let _ = DeleteObject(hbmp);
                return pixels;
            }
        }
        None
    }
}

unsafe fn extract_mf_thumbnail(
    path: &str,
    max_w: u32,
    max_h: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    let url = HSTRING::from(path);
    let reader = {
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 2).ok()?;
        let attrs = attrs.unwrap();
        let _ = attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1);
        MFCreateSourceReaderFromURL(&url, &attrs).or_else(|_| {
            let mut fallback: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut fallback, 1)?;
            let fallback = fallback.unwrap();
            let _ = fallback.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1);
            MFCreateSourceReaderFromURL(&url, &fallback)
        })
    }
    .ok()?;

    let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
    reader
        .SetStreamSelection(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, true)
        .ok()?;

    let out_type: IMFMediaType = MFCreateMediaType().ok()?;
    out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok()?;
    out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).ok()?;
    if let Ok(native_mt) = reader.GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0)
    {
        let rot = native_mt.GetUINT32(&MF_MT_VIDEO_ROTATION).unwrap_or(0) % 360;
        if rot != 0 {
            let _ = out_type.SetUINT32(&MF_MT_VIDEO_ROTATION, 0);
            if rot == 90 || rot == 270 {
                if let Ok(packed) = native_mt.GetUINT64(&MF_MT_FRAME_SIZE) {
                    let nw = ((packed >> 32) as u32).max(2);
                    let nh = ((packed & 0xFFFF_FFFF) as u32).max(2);
                    let _ = out_type.SetUINT64(&MF_MT_FRAME_SIZE, ((nh as u64) << 32) | (nw as u64));
                }
            }
        }
    }
    if reader
        .SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &out_type)
        .is_err()
    {
        let plain: IMFMediaType = MFCreateMediaType().ok()?;
        plain.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok()?;
        plain.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).ok()?;
        reader
            .SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &plain)
            .ok()?;
    }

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
    let packed = cur_mt
        .GetUINT64(&MF_MT_FRAME_SIZE)
        .unwrap_or((1920u64 << 32) | 1080);
    let w = ((packed >> 32) as u32).max(2);
    let h = ((packed & 0xFFFF_FFFF) as u32).max(2);

    let buffer = sample.ConvertToContiguousBuffer().ok()?;
    let scale = (max_w as f32 / w as f32).min(max_h as f32 / h as f32).min(1.0);
    let nw = ((w as f32 * scale).round() as u32).clamp(1, max_w);
    let nh = ((h as f32 * scale).round() as u32).clamp(1, max_h);

    let mut out = vec![0u8; (nw * nh * 4) as usize];
    if let Ok(buf2d) = buffer.cast::<IMF2DBuffer>() {
        let mut scan0 = std::ptr::null_mut();
        let mut pitch = 0i32;
        if buf2d.Lock2D(&mut scan0, &mut pitch).is_ok() {
            let ok = !scan0.is_null() && pitch != 0;
            if ok {
                for dy in 0..nh {
                    let sy = ((dy as u64 * h as u64) / nh as u64).min((h - 1) as u64) as isize;
                    let src_row = scan0.offset(sy * pitch as isize);
                    for dx in 0..nw {
                        let sx = ((dx as u64 * w as u64) / nw as u64).min((w - 1) as u64) as usize;
                        let p = src_row.add(sx * 4);
                        let di = (dy as usize * nw as usize + dx as usize) * 4;
                        out[di] = *p;
                        out[di + 1] = *p.add(1);
                        out[di + 2] = *p.add(2);
                        out[di + 3] = 255;
                    }
                }
            }
            let _ = buf2d.Unlock2D();
            if ok {
                return Some((nw, nh, out));
            }
        }
    }

    let mut ptr = std::ptr::null_mut();
    let mut cur_len = 0u32;
    if buffer.Lock(&mut ptr, None, Some(&mut cur_len)).is_ok() {
        let ok = !ptr.is_null() && cur_len >= w * h * 4;
        if ok {
            let stride = (w * 4) as usize;
            for dy in 0..nh {
                let sy = ((dy as u64 * h as u64) / nh as u64).min((h - 1) as u64) as usize;
                let src_row = ptr.add(sy * stride);
                for dx in 0..nw {
                    let sx = ((dx as u64 * w as u64) / nw as u64).min((w - 1) as u64) as usize;
                    let p = src_row.add(sx * 4);
                    let di = (dy as usize * nw as usize + dx as usize) * 4;
                    out[di] = *p;
                    out[di + 1] = *p.add(1);
                    out[di + 2] = *p.add(2);
                    out[di + 3] = 255;
                }
            }
        }
        let _ = buffer.Unlock();
        if ok {
            return Some((nw, nh, out));
        }
    }
    None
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

    // Cap thumbnail dimensions to <= 320x180 even if Shell returned an oversized cached bitmap
    // (SIIGBF_BIGGERSIZEOK can return 1024x1024 or 1920x1080 -> 4-8 MB per card vs ~230 KB).
    if w > 320 || h > 180 {
        let scale = (320.0 / w as f32).min(180.0 / h as f32);
        let nw = ((w as f32 * scale).round() as u32).clamp(1, 320);
        let nh = ((h as f32 * scale).round() as u32).clamp(1, 180);
        let mut small = vec![0u8; (nw * nh * 4) as usize];
        for dy in 0..nh {
            let sy = ((dy as u64 * h as u64) / nh as u64).min((h - 1) as u64) as usize;
            for dx in 0..nw {
                let sx = ((dx as u64 * w as u64) / nw as u64).min((w - 1) as u64) as usize;
                let si = (sy * w as usize + sx) * 4;
                let di = (dy as usize * nw as usize + dx as usize) * 4;
                small[di..di + 4].copy_from_slice(&data[si..si + 4]);
            }
        }
        return Some((nw, nh, small));
    }

    Some((w, h, data))
}
