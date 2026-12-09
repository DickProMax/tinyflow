use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::thread;

use windows::core::{HSTRING, Interface, PCWSTR};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFAttributes, IMFMediaType, IMFSample, MFCreateAttributes, MFCreateMediaType,
    MFCreateSourceReaderFromURL, MFMediaType_Video, MFShutdown, MFStartup, MFVideoFormat_RGB32,
    MFSTARTUP_LITE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{DesktopWallpaper, IDesktopWallpaper, DWPOS_FILL, DWPOS_FIT, DWPOS_SPAN, DWPOS_STRETCH};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SPI_SETDESKWALLPAPER,
};

use crate::config::{AppConfig, MultiMonitorMode, ScaleMode};

/// Asynchronously extracts frame 0 of `video_path` into a lightweight `.bmp` and sets it as the
/// underlying Windows static desktop wallpaper so Hibernate / sleep-wake / app exit never flashes.
pub fn sync_first_frame_async(
    video_path: String,
    scale_mode: ScaleMode,
    multi_mode: MultiMonitorMode,
) {
    if video_path.is_empty() {
        return;
    }
    thread::Builder::new()
        .name("tinyflow-static-sync".to_string())
        .spawn(move || {
            let _ = sync_first_frame_blocking(&video_path, scale_mode, multi_mode);
        })
        .ok();
}

fn sync_first_frame_blocking(
    video_path: &str,
    scale_mode: ScaleMode,
    multi_mode: MultiMonitorMode,
) -> Result<(), String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let mf_ok = MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok();
        let res = if mf_ok {
            let r = extract_and_apply(video_path, scale_mode, multi_mode);
            let _ = MFShutdown();
            r
        } else {
            Err("MFStartup failed".to_string())
        };
        CoUninitialize();
        res
    }
}

unsafe fn extract_and_apply(
    video_path: &str,
    scale_mode: ScaleMode,
    multi_mode: MultiMonitorMode,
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
    let packed = cur_mt.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or((1920u64 << 32) | 1080);
    let width = ((packed >> 32) as u32).max(2);
    let height = ((packed & 0xFFFF_FFFF) as u32).max(2);

    let buffer = sample.ConvertToContiguousBuffer().map_err(|e| e.to_string())?;
    let bmp_path = AppConfig::config_dir().join("static_fallback.bmp");
    if let Some(parent) = bmp_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let mut written = false;
    if let Ok(buf2d) = buffer.cast::<IMF2DBuffer>() {
        let mut scan0 = std::ptr::null_mut();
        let mut pitch = 0i32;
        if buf2d.Lock2D(&mut scan0, &mut pitch).is_ok() {
            if !scan0.is_null() && pitch != 0 {
                let _ = write_bgra_bmp(&bmp_path, width, height, scan0, pitch);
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
                let _ = write_bgra_bmp(&bmp_path, width, height, ptr, stride);
                written = true;
            }
            let _ = buffer.Unlock();
        }
    }
    if !written {
        return Err("failed to read RGB32 buffer".to_string());
    }

    let bmp_h = HSTRING::from(bmp_path.as_os_str());
    let applied = if let Ok(dw) = CoCreateInstance::<_, IDesktopWallpaper>(&DesktopWallpaper, None, CLSCTX_ALL) {
        let pos = if multi_mode == MultiMonitorMode::Span {
            DWPOS_SPAN
        } else {
            match scale_mode {
                ScaleMode::Cover => DWPOS_FILL,
                ScaleMode::Contain => DWPOS_FIT,
                ScaleMode::Stretch => DWPOS_STRETCH,
            }
        };
        let _ = dw.SetPosition(pos);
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

/// Writes a top-down 24-bit BMP (compact, zero external image-encoder dependency).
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
    // Positive height = standard bottom-up DIB (universally supported by Windows wallpaper loaders)
    header[22..26].copy_from_slice(&(height as i32).to_le_bytes());
    header[26..28].copy_from_slice(&1u16.to_le_bytes());
    header[28..30].copy_from_slice(&24u16.to_le_bytes());
    header[34..38].copy_from_slice(&(img_size as u32).to_le_bytes());

    let tmp = path.with_extension("bmp.tmp");
    let mut f = File::create(&tmp)?;
    f.write_all(&header)?;

    let mut row = vec![0u8; row_bytes];
    for y in (0..height as isize).rev() {
        let src_row = scan0.offset(y * pitch as isize);
        for x in 0..width as usize {
            let p = src_row.add(x * 4);
            row[x * 3] = *p;
            row[x * 3 + 1] = *p.add(1);
            row[x * 3 + 2] = *p.add(2);
        }
        f.write_all(&row)?;
    }
    drop(f);
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}
