use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::thread;

use windows::core::{HSTRING, Interface, PCWSTR, PWSTR};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFAttributes, IMFMediaType, IMFSample, MFCreateAttributes, MFCreateMediaType,
    MFCreateSourceReaderFromURL, MFMediaType_Video, MFShutdown, MFStartup, MFVideoArea,
    MFVideoFormat_RGB32, MFSTARTUP_LITE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE,
    MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    DesktopWallpaper, IDesktopWallpaper, DESKTOP_WALLPAPER_POSITION, DWPOS_FILL, DWPOS_FIT,
    DWPOS_STRETCH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SPI_SETDESKWALLPAPER,
};

use crate::config::{AppConfig, ScaleMode};

/// Reads the user's current Windows static desktop wallpaper and position so TinyFlow can
/// cleanly restore it if the user disables static sync or uninstalls the app.
pub fn capture_original_wallpaper() -> Option<(String, i32)> {
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let result = (|| {
            let dw: IDesktopWallpaper =
                CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL).ok()?;
            let pw: PWSTR = dw.GetWallpaper(PCWSTR::null()).ok()?;
            let path = pwstr_to_string_and_free(pw);
            let pos = dw.GetPosition().map(|p| p.0).unwrap_or(DWPOS_FILL.0);
            if path.is_empty() || is_tinyflow_fallback_path(&path) {
                None
            } else {
                Some((path, pos))
            }
        })();
        if com_ok {
            CoUninitialize();
        }
        result
    }
}

/// Restores the user's previously backed-up Windows static desktop wallpaper & position.
pub fn restore_original_wallpaper(original_path: &str, original_pos: i32) {
    if original_path.is_empty()
        || is_tinyflow_fallback_path(original_path)
        || !Path::new(original_path).exists()
    {
        return;
    }
    let path_owned = original_path.to_string();
    thread::Builder::new()
        .name("tinyflow-static-restore".to_string())
        .spawn(move || {
            restore_original_wallpaper_blocking(&path_owned, original_pos);
        })
        .ok();
}

pub fn restore_original_wallpaper_blocking(original_path: &str, original_pos: i32) {
    if original_path.is_empty()
        || is_tinyflow_fallback_path(original_path)
        || !Path::new(original_path).exists()
    {
        return;
    }
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let h_path = HSTRING::from(original_path);
        let applied = if let Ok(dw) =
            CoCreateInstance::<_, IDesktopWallpaper>(&DesktopWallpaper, None, CLSCTX_ALL)
        {
            if original_pos >= 0 {
                let _ = dw.SetPosition(DESKTOP_WALLPAPER_POSITION(original_pos));
            }
            dw.SetWallpaper(PCWSTR::null(), &h_path).is_ok()
        } else {
            false
        };

        if !applied {
            let wide: Vec<u16> = original_path
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let _ = SystemParametersInfoW(
                SPI_SETDESKWALLPAPER,
                0,
                Some(wide.as_ptr() as *mut _),
                SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
            );
        }
        if com_ok {
            CoUninitialize();
        }
    }
}

static SYNC_GEN: AtomicU64 = AtomicU64::new(0);
static SYNC_LOCK: Mutex<()> = Mutex::new(());

/// Asynchronously extracts frame 0 of `video_path` into a standard 24-bit BMP and sets it
/// as the underlying Windows static desktop wallpaper so Hibernate / sleep-wake / exit never flashes.
/// Serialized with a generation counter so rapid wallpaper switching skips stale jobs cleanly.
pub fn sync_first_frame_async(video_path: String, scale_mode: ScaleMode, cover_offset_x: u8) {
    if video_path.is_empty() {
        return;
    }
    let my_gen = SYNC_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    let clamped_offset = cover_offset_x.min(100);
    thread::Builder::new()
        .name("tinyflow-static-sync".to_string())
        .stack_size(256 * 1024)
        .spawn(move || {
            let Ok(_guard) = SYNC_LOCK.lock() else {
                return;
            };
            if SYNC_GEN.load(Ordering::Acquire) != my_gen {
                return;
            };
            let _ = sync_first_frame_blocking(&video_path, scale_mode, clamped_offset);
        })
        .ok();
}

fn sync_first_frame_blocking(
    video_path: &str,
    scale_mode: ScaleMode,
    cover_offset_x: u8,
) -> Result<(), String> {
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let mf_ok = MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok();
        let res = if mf_ok {
            let r = extract_and_apply(video_path, scale_mode, cover_offset_x);
            let _ = MFShutdown();
            r
        } else {
            Err("MFStartup failed".to_string())
        };
        if com_ok {
            CoUninitialize();
        }
        crate::player::trim_working_set();
        res
    }
}

unsafe fn extract_and_apply(
    video_path: &str,
    scale_mode: ScaleMode,
    cover_offset_x: u8,
) -> Result<(), String> {
    if video_path.is_empty() || !Path::new(video_path).exists() {
        return Ok(());
    }
    let pos = match scale_mode {
        ScaleMode::Cover => DWPOS_FILL,
        ScaleMode::Contain => DWPOS_FIT,
        ScaleMode::Stretch => DWPOS_STRETCH,
    };

    let dw = CoCreateInstance::<_, IDesktopWallpaper>(&DesktopWallpaper, None, CLSCTX_ALL).ok();
    if let Some(ref dw) = dw {
        let _ = dw.SetPosition(pos);
    }

    let bmp_path = AppConfig::config_dir().join("static_fallback.bmp");
    extract_first_frame_bmp(video_path, &bmp_path, scale_mode, cover_offset_x)?;

    let bmp_h = HSTRING::from(bmp_path.as_os_str());
    let applied = if let Some(ref dw) = dw {
        dw.SetWallpaper(PCWSTR::null(), &bmp_h).is_ok()
    } else {
        false
    };

    if !applied {
        let wide: Vec<u16> = bmp_path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let _ = SystemParametersInfoW(
            SPI_SETDESKWALLPAPER,
            0,
            Some(wide.as_ptr() as *mut _),
            SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
        );
    }

    Ok(())
}

unsafe fn extract_first_frame_bmp(
    video_path: &str,
    bmp_path: &PathBuf,
    scale_mode: ScaleMode,
    cover_offset_x: u8,
) -> Result<(), String> {
    let mut attrs: Option<IMFAttributes> = None;
    MFCreateAttributes(&mut attrs, 2).map_err(|e| e.to_string())?;
    let attrs = attrs.unwrap();
    attrs
        .SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)
        .map_err(|e| e.to_string())?;

    let url = HSTRING::from(video_path);
    let reader = MFCreateSourceReaderFromURL(&url, &attrs).map_err(|e| e.to_string())?;
    let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
    reader
        .SetStreamSelection(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, true)
        .map_err(|e| e.to_string())?;

    let out_type: IMFMediaType = MFCreateMediaType().map_err(|e| e.to_string())?;
    out_type
        .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
        .map_err(|e| e.to_string())?;
    out_type
        .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)
        .map_err(|e| e.to_string())?;
    reader
        .SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &out_type)
        .map_err(|e| e.to_string())?;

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
            .map_err(|e| e.to_string())?;
        if sample.is_some() {
            break;
        }
    }
    let Some(sample) = sample else {
        return Err("no frame decoded".to_string());
    };

    let cur_mt = reader
        .GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32)
        .map_err(|e| e.to_string())?;
    let native_mt = reader
        .GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0)
        .ok();
    let packed = cur_mt
        .GetUINT64(&MF_MT_FRAME_SIZE)
        .unwrap_or((1920u64 << 32) | 1080);
    let width = ((packed >> 32) as u32).max(2);
    let height = ((packed & 0xFFFF_FFFF) as u32).max(2);

    // Match `VideoDecoder` + `DirectCompPresenter` 1:1 by reading `MF_MT_MINIMUM_DISPLAY_APERTURE`
    // (stripping H.264 16px macroblock padding such as 1088 -> 1080!) and pixel aspect ratio (PAR).
    let (ap_x, ap_y, ap_w, ap_h) = read_display_aperture(&cur_mt)
        .or_else(|| native_mt.as_ref().and_then(|mt| read_display_aperture(mt)))
        .unwrap_or((0, 0, width, height));
    let ap_x = ap_x.min(width.saturating_sub(2));
    let ap_y = ap_y.min(height.saturating_sub(2));
    let ap_w = ap_w.min(width.saturating_sub(ap_x)).max(2);
    let ap_h = ap_h.min(height.saturating_sub(ap_y)).max(2);

    let par = read_par(&cur_mt)
        .or_else(|| native_mt.as_ref().and_then(|mt| read_par(mt)))
        .unwrap_or(1.0);

    let mon_dims = crate::desktop::primary_monitor()
        .map(|m| (m.width().max(2) as u32, m.height().max(2) as u32));
    let (crop_x, crop_y, out_w, out_h) = compute_static_crop_rect(
        width,
        height,
        ap_x,
        ap_y,
        ap_w,
        ap_h,
        par,
        mon_dims,
        scale_mode,
        cover_offset_x,
    );

    let buffer = sample
        .ConvertToContiguousBuffer()
        .map_err(|e| e.to_string())?;
    if let Some(parent) = bmp_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let mut written = false;
    if let Ok(buf2d) = buffer.cast::<IMF2DBuffer>() {
        let mut scan0 = std::ptr::null_mut();
        let mut pitch = 0i32;
        if buf2d.Lock2D(&mut scan0, &mut pitch).is_ok() {
            if !scan0.is_null() && pitch != 0 {
                let _ = write_bgra_bmp_region(
                    bmp_path,
                    out_w,
                    out_h,
                    scan0,
                    pitch,
                    crop_x,
                    crop_y,
                );
                written = true;
            }
            let _ = buf2d.Unlock2D();
        }
    }
    if !written {
        let mut ptr = std::ptr::null_mut();
        let mut cur_len = 0u32;
        if buffer.Lock(&mut ptr, None, Some(&mut cur_len)).is_ok() {
            let stride = (width * 4) as i32;
            if !ptr.is_null() && cur_len >= width * height * 4 {
                let _ = write_bgra_bmp_region(
                    bmp_path,
                    out_w,
                    out_h,
                    ptr,
                    stride,
                    crop_x,
                    crop_y,
                );
                written = true;
            }
            let _ = buffer.Unlock();
        }
    }
    if !written {
        return Err("failed to read RGB32 buffer".to_string());
    }
    Ok(())
}

/// Removes TinyFlow's temporary `static_fallback*.bmp` files (used during uninstall).
pub fn cleanup_fallback_bmps() {
    let dir = AppConfig::config_dir();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name.starts_with("static_fallback") && name.ends_with(".bmp") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

fn is_tinyflow_fallback_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.contains("\\tinyflow\\static_fallback") && lower.ends_with(".bmp")
}

unsafe fn pwstr_to_string_and_free(pw: PWSTR) -> String {
    if pw.0.is_null() {
        return String::new();
    }
    let s = pw.to_string().unwrap_or_default();
    CoTaskMemFree(Some(pw.0 as *const _));
    s
}

unsafe fn read_display_aperture(mt: &IMFMediaType) -> Option<(u32, u32, u32, u32)> {
    let mut area_bytes = [0u8; std::mem::size_of::<MFVideoArea>()];
    let mut blob_size = 0u32;
    if mt
        .GetBlob(
            &MF_MT_MINIMUM_DISPLAY_APERTURE,
            &mut area_bytes,
            Some(&mut blob_size),
        )
        .is_ok()
        && blob_size as usize == std::mem::size_of::<MFVideoArea>()
    {
        let area: MFVideoArea = std::ptr::read_unaligned(area_bytes.as_ptr() as *const _);
        if area.Area.cx >= 2 && area.Area.cy >= 2 {
            return Some((
                area.OffsetX.value.max(0) as u32,
                area.OffsetY.value.max(0) as u32,
                area.Area.cx as u32,
                area.Area.cy as u32,
            ));
        }
    }
    None
}

unsafe fn read_par(mt: &IMFMediaType) -> Option<f64> {
    let packed = mt.GetUINT64(&MF_MT_PIXEL_ASPECT_RATIO).ok()?;
    let num = (packed >> 32) as u32;
    let den = (packed & 0xFFFF_FFFF) as u32;
    if num > 0 && den > 0 {
        Some(num as f64 / den as f64)
    } else {
        None
    }
}

/// Computes the exact even-aligned crop rectangle `(x, y, w, h)` for `static_fallback.bmp`
/// matching `DirectCompPresenter::compute_layout_rects_par` pixel-for-pixel so waking from
/// Zero-VRAM Deep Sleep produces 0.00% zoom/scale jump.
#[allow(clippy::too_many_arguments)]
fn compute_static_crop_rect(
    coded_w: u32,
    coded_h: u32,
    ap_x: u32,
    ap_y: u32,
    ap_w: u32,
    ap_h: u32,
    par: f64,
    mon_dims: Option<(u32, u32)>,
    scale_mode: ScaleMode,
    cover_offset_x: u8,
) -> (u32, u32, u32, u32) {
    let mut x = ap_x;
    let mut y = ap_y;
    let mut w = ap_w;
    let mut h = ap_h;

    if scale_mode == ScaleMode::Cover {
        if let Some((mw, mh)) = mon_dims {
            let src_ar = (ap_w as f64 * par) / ap_h.max(2) as f64;
            let dst_ar = mw.max(2) as f64 / mh.max(2) as f64;
            if src_ar > dst_ar {
                let cw = (((ap_h as f64 * dst_ar / par).round() as u32).clamp(2, ap_w) & !1).max(2);
                let extra = ap_w.saturating_sub(cw);
                let frac = cover_offset_x.min(100) as f64 / 100.0;
                let left = (ap_x + ((extra as f64 * frac).round() as u32).min(extra)) & !1;
                x = left;
                w = cw;
            } else {
                let ch = (((ap_w as f64 * par / dst_ar).round() as u32).clamp(2, ap_h) & !1).max(2);
                let top = (ap_y + ap_h.saturating_sub(ch) / 2) & !1;
                y = top;
                h = ch;
            }
        }
    }

    let x = x.min(coded_w.saturating_sub(2));
    let y = y.min(coded_h.saturating_sub(2));
    let w = w.min(coded_w.saturating_sub(x)).max(2);
    let h = h.min(coded_h.saturating_sub(y)).max(2);
    (x, y, w, h)
}

/// Writes a standard bottom-up 24-bit BMP of sub-region `(crop_x, crop_y, width, height)`
/// (universally supported by Windows wallpaper loaders).
unsafe fn write_bgra_bmp_region(
    path: &PathBuf,
    width: u32,
    height: u32,
    scan0: *const u8,
    pitch: i32,
    crop_x: u32,
    crop_y: u32,
) -> std::io::Result<()> {
    let row_bytes = ((width * 3 + 3) & !3) as usize;
    let img_size = row_bytes * height as usize;
    let file_size = 54 + img_size;

    let mut header = [0u8; 54];
    header[0] = b'B';
    header[1] = b'M';
    header[2..6].copy_from_slice(&(file_size as u32).to_le_bytes());
    header[10..14].copy_from_slice(&54u32.to_le_bytes());
    header[14..18].copy_from_slice(&40u32.to_le_bytes());
    header[18..22].copy_from_slice(&(width as i32).to_le_bytes());
    // Positive height = standard bottom-up DIB
    header[22..26].copy_from_slice(&(height as i32).to_le_bytes());
    header[26..28].copy_from_slice(&1u16.to_le_bytes());
    header[28..30].copy_from_slice(&24u16.to_le_bytes());
    header[34..38].copy_from_slice(&(img_size as u32).to_le_bytes());

    let tmp = path.with_extension(format!("bmp.{}.tmp", std::process::id()));
    let f = File::create(&tmp)?;
    let mut writer = BufWriter::with_capacity(256 * 1024, f);
    writer.write_all(&header)?;

    let mut row = vec![0u8; row_bytes];
    let x_byte_off = crop_x as usize * 4;
    for y in (0..height as isize).rev() {
        let src_row = scan0
            .offset((crop_y as isize + y) * pitch as isize)
            .add(x_byte_off);
        for x in 0..width as usize {
            let p = src_row.add(x * 4);
            row[x * 3] = *p;
            row[x * 3 + 1] = *p.add(1);
            row[x * 3 + 2] = *p.add(2);
        }
        writer.write_all(&row)?;
    }
    writer.flush()?;
    drop(writer);
    crate::config::atomic_replace_file(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_tinyflow_fallback_bmp_paths() {
        assert!(is_tinyflow_fallback_path(
            r"C:\Users\1\AppData\Local\TinyFlow\static_fallback.bmp"
        ));
        assert!(is_tinyflow_fallback_path(
            r"C:\Users\1\AppData\Local\TinyFlow\static_fallback_1.bmp"
        ));
        assert!(!is_tinyflow_fallback_path(
            r"C:\Windows\Web\Wallpaper\Windows\img0.jpg"
        ));
    }

    #[test]
    fn static_crop_strips_1088_padding_and_matches_live_cover_crop_exactly() {
        // 2560x1080 display inside 2560x1088 coded H.264 buffer on 3200x2000 (16:10) display:
        // must crop to 1728x1080 (NOT 2560x1088) so live video & static fallback have 0% scale jump!
        assert_eq!(
            compute_static_crop_rect(2560, 1088, 0, 0, 2560, 1080, 1.0, Some((3200, 2000)), ScaleMode::Cover, 50),
            (416, 0, 1728, 1080)
        );
        assert_eq!(
            compute_static_crop_rect(2560, 1088, 0, 0, 2560, 1080, 1.0, Some((3200, 2000)), ScaleMode::Cover, 0),
            (0, 0, 1728, 1080)
        );
        assert_eq!(
            compute_static_crop_rect(2560, 1088, 0, 0, 2560, 1080, 1.0, Some((3200, 2000)), ScaleMode::Cover, 100),
            (832, 0, 1728, 1080)
        );
        // Contain mode still strips the 8px bottom macroblock padding (1088 -> 1080)
        assert_eq!(
            compute_static_crop_rect(2560, 1088, 0, 0, 2560, 1080, 1.0, Some((3200, 2000)), ScaleMode::Contain, 50),
            (0, 0, 2560, 1080)
        );
    }
}
