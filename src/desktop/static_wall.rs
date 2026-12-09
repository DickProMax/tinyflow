use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::thread;

use windows::core::{HSTRING, Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::RECT;
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFAttributes, IMFMediaType, IMFSample, MFCreateAttributes, MFCreateMediaType,
    MFCreateSourceReaderFromURL, MFMediaType_Video, MFShutdown, MFStartup, MFVideoFormat_RGB32,
    MFSTARTUP_LITE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_MT_VIDEO_ROTATION,
    MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING,
    MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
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

use crate::config::{AppConfig, MultiMonitorMode, ScaleMode};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticSyncTarget {
    /// `None` applies globally to all monitors; `Some(rect)` targets the matching monitor in Independent mode.
    pub monitor_rect: Option<(i32, i32, i32, i32)>,
    pub video_path: String,
}

/// Reads the user's current Windows static desktop wallpaper and position so TinyFlow can
/// cleanly restore it if the user disables static sync or uninstalls the app.
pub fn capture_original_wallpaper() -> Option<(String, i32)> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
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
        CoUninitialize();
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
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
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
        CoUninitialize();
    }
}

static SYNC_GEN: AtomicU64 = AtomicU64::new(0);
static SYNC_LOCK: Mutex<()> = Mutex::new(());

/// Asynchronously extracts frame 0 of each target video into a standard 24-bit BMP and sets it
/// as the underlying Windows static desktop wallpaper (global for Clone, or per-monitor
/// via `IDesktopWallpaper` in Independent mode) so Hibernate / sleep-wake / exit never flashes.
/// Serialized with a generation counter so rapid wallpaper switching skips stale jobs cleanly.
pub fn sync_first_frames_async(
    targets: Vec<StaticSyncTarget>,
    scale_mode: ScaleMode,
    multi_mode: MultiMonitorMode,
) {
    if targets.is_empty() {
        return;
    }
    let my_gen = SYNC_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    thread::Builder::new()
        .name("tinyflow-static-sync".to_string())
        .spawn(move || {
            let Ok(_guard) = SYNC_LOCK.lock() else {
                return;
            };
            if SYNC_GEN.load(Ordering::Acquire) != my_gen {
                return;
            }
            let _ = sync_first_frames_blocking(&targets, scale_mode, multi_mode);
        })
        .ok();
}

fn sync_first_frames_blocking(
    targets: &[StaticSyncTarget],
    scale_mode: ScaleMode,
    multi_mode: MultiMonitorMode,
) -> Result<(), String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let mf_ok = MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok();
        let res = if mf_ok {
            let r = extract_and_apply_all(targets, scale_mode, multi_mode);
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

unsafe fn extract_and_apply_all(
    targets: &[StaticSyncTarget],
    scale_mode: ScaleMode,
    multi_mode: MultiMonitorMode,
) -> Result<(), String> {
    let pos = match scale_mode {
        ScaleMode::Cover => DWPOS_FILL,
        ScaleMode::Contain => DWPOS_FIT,
        ScaleMode::Stretch => DWPOS_STRETCH,
    };

    let dw = CoCreateInstance::<_, IDesktopWallpaper>(&DesktopWallpaper, None, CLSCTX_ALL).ok();
    if let Some(ref dw) = dw {
        let _ = dw.SetPosition(pos);
    }

    // Per-monitor independent sync when multiple monitors have distinct videos
    if multi_mode == MultiMonitorMode::Independent
        && targets.iter().all(|t| t.monitor_rect.is_some())
    {
        if let Some(ref dw) = dw {
            let count = dw.GetMonitorDevicePathCount().unwrap_or(0);
            let mut dw_monitors: Vec<(String, RECT)> = Vec::new();
            for i in 0..count {
                if let Ok(pw) = dw.GetMonitorDevicePathAt(i) {
                    let id = pwstr_to_string_and_free(pw);
                    let id_h = HSTRING::from(&id);
                    if let Ok(rc) = dw.GetMonitorRECT(&id_h) {
                        dw_monitors.push((id, rc));
                    }
                }
            }

            if !dw_monitors.is_empty() {
                for (idx, target) in targets.iter().enumerate() {
                    if target.video_path.is_empty() || !Path::new(&target.video_path).exists() {
                        continue;
                    }
                    let Some((l, t, r, b)) = target.monitor_rect else {
                        continue;
                    };
                    let Some((mon_id, _)) = dw_monitors
                        .iter()
                        .find(|(_, rc)| rc.left == l && rc.top == t && rc.right == r && rc.bottom == b)
                    else {
                        continue;
                    };
                    let bmp_path =
                        AppConfig::config_dir().join(format!("static_fallback_{}.bmp", idx));
                    if extract_first_frame_bmp(&target.video_path, &bmp_path).is_ok() {
                        let id_h = HSTRING::from(mon_id);
                        let bmp_h = HSTRING::from(bmp_path.as_os_str());
                        let _ = dw.SetWallpaper(&id_h, &bmp_h);
                    }
                }
                return Ok(());
            }
        }
    }

    // Global sync (Clone / single-monitor / fallback)
    let Some(first) = targets
        .iter()
        .find(|t| !t.video_path.is_empty() && Path::new(&t.video_path).exists())
    else {
        return Ok(());
    };
    let bmp_path = AppConfig::config_dir().join("static_fallback.bmp");
    extract_first_frame_bmp(&first.video_path, &bmp_path)?;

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

unsafe fn extract_first_frame_bmp(video_path: &str, bmp_path: &PathBuf) -> Result<(), String> {
    // Native WIC static frame-0 extraction for animated GIF / WebP wallpapers.
    if crate::player::probe::is_wic_animation_file(Path::new(video_path)) {
        if let Some((w, h, bgra)) =
            crate::player::gif_decoder::extract_wic_thumbnail(video_path, 3840, 2160)
        {
            if let Some(parent) = bmp_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            write_bgra_bmp(bmp_path, w, h, bgra.as_ptr(), (w * 4) as i32)
                .map_err(|e| e.to_string())?;
            return Ok(());
        }
    }

    let url = HSTRING::from(video_path);
    // Prefer Advanced Video Processing so rotated QuickTime `.mov` files render upright in static fallback.
    let reader = {
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 2).map_err(|e| e.to_string())?;
        let attrs = attrs.unwrap();
        let _ = attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1);
        MFCreateSourceReaderFromURL(&url, &attrs).or_else(|_| {
            let mut fb: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut fb, 2)?;
            let fb = fb.unwrap();
            fb.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
            MFCreateSourceReaderFromURL(&url, &fb)
        })
    }
    .map_err(|e| e.to_string())?;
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
        let plain: IMFMediaType = MFCreateMediaType().map_err(|e| e.to_string())?;
        plain
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| e.to_string())?;
        plain
            .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)
            .map_err(|e| e.to_string())?;
        reader
            .SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &plain)
            .map_err(|e| e.to_string())?;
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
    let packed = cur_mt
        .GetUINT64(&MF_MT_FRAME_SIZE)
        .unwrap_or((1920u64 << 32) | 1080);
    let width = ((packed >> 32) as u32).max(2);
    let height = ((packed & 0xFFFF_FFFF) as u32).max(2);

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
                let _ = write_bgra_bmp(bmp_path, width, height, scan0, pitch);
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
                let _ = write_bgra_bmp(bmp_path, width, height, ptr, stride);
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

/// Writes a standard bottom-up 24-bit BMP (universally supported by Windows wallpaper loaders).
unsafe fn write_bgra_bmp(
    path: &PathBuf,
    width: u32,
    height: u32,
    scan0: *const u8,
    pitch: i32,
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
    for y in (0..height as isize).rev() {
        let src_row = scan0.offset(y * pitch as isize);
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
}
