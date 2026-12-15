use windows::core::PCWSTR;
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DestroyIcon, DrawIconEx, LoadImageW, DI_NORMAL, HICON, ICONINFO,
    IMAGE_ICON, LR_DEFAULTCOLOR, SM_CXICON, SM_CXSMICON,
};

/// Resource ID of the embedded multi-resolution `assets/tinyflow.ico` compiled by `build.rs`.
const APP_ICON_RES_ID: PCWSTR = PCWSTR(std::ptr::without_provenance(1));

/// Loads the embedded high-DPI TinyFlow icon at an exact pixel dimension (e.g. 16..256px),
/// falling back to a matching procedural Edge-style flowing-water icon if PE resources are absent.
pub fn create_app_icon_sized(size_px: i32) -> Option<HICON> {
    let sz = size_px.clamp(16, 256);
    if let Some(ic) = load_embedded_icon(sz) {
        return Some(ic);
    }
    create_procedural_fallback_icon(sz)
}

/// Loads the system-DPI small icon suitable for the Win11 taskbar tray & window titlebar.
pub fn create_app_icon() -> Option<HICON> {
    let sz = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, 144) }.clamp(16, 64);
    create_app_icon_sized(sz)
}

/// Loads DPI-matched `(big_icon, small_icon)` for a top-level Win11 window (`ICON_BIG` / `ICON_SMALL`).
pub fn create_window_icons(dpi: u32) -> (Option<HICON>, Option<HICON>) {
    let dpi = dpi.max(96);
    let big_sz = unsafe { GetSystemMetricsForDpi(SM_CXICON, dpi) }.clamp(32, 128);
    let small_sz = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, dpi) }.clamp(16, 64);
    (
        create_app_icon_sized(big_sz),
        create_app_icon_sized(small_sz),
    )
}

/// Renders the TinyFlow icon into a premultiplied 32-bit BGRA pixel buffer suitable for
/// `ID2D1DeviceContext::CreateBitmap` (`D2D1_ALPHA_MODE_PREMULTIPLIED`), zero duplicate binary assets.
pub fn render_app_icon_bgra(size_px: u32) -> Option<Vec<u8>> {
    let sz = size_px.clamp(16, 256) as i32;
    let hicon = create_app_icon_sized(sz)?;
    let result = unsafe { rasterize_hicon_to_bgra(hicon, sz) };
    unsafe {
        let _ = DestroyIcon(hicon);
    }
    result
}

fn load_embedded_icon(size_px: i32) -> Option<HICON> {
    unsafe {
        let hinst = GetModuleHandleW(None).ok()?;
        let handle = LoadImageW(
            hinst,
            APP_ICON_RES_ID,
            IMAGE_ICON,
            size_px,
            size_px,
            LR_DEFAULTCOLOR,
        )
        .ok()?;
        if handle.0.is_null() {
            None
        } else {
            Some(HICON(handle.0))
        }
    }
}

unsafe fn rasterize_hicon_to_bgra(hicon: HICON, size: i32) -> Option<Vec<u8>> {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size, // top-down 32-bit BGRA
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
    let dib = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
    if bits.is_null() {
        let _ = DeleteObject(dib);
        return None;
    }

    let byte_len = (size * size * 4) as usize;
    std::ptr::write_bytes(bits as *mut u8, 0, byte_len);

    let hdc = CreateCompatibleDC(None);
    let old = SelectObject(hdc, dib);
    let ok = DrawIconEx(hdc, 0, 0, hicon, size, size, 0, None, DI_NORMAL).is_ok();
    SelectObject(hdc, old);
    let _ = DeleteDC(hdc);

    let mut out = if ok {
        let slice = std::slice::from_raw_parts(bits as *const u8, byte_len);
        Some(slice.to_vec())
    } else {
        None
    };
    let _ = DeleteObject(dib);

    // Ensure strict premultiplied BGRA invariant (channel <= alpha) for Direct2D.
    if let Some(buf) = out.as_mut() {
        for px in buf.as_chunks_mut::<4>().0 {
            let a = px[3];
            if px[0] > a || px[1] > a || px[2] > a {
                let af = a as u16;
                px[0] = ((px[0] as u16 * af + 127) / 255) as u8;
                px[1] = ((px[1] as u16 * af + 127) / 255) as u8;
                px[2] = ((px[2] as u16 * af + 127) / 255) as u8;
            }
        }
    }
    out
}

/// Procedural Edge-inspired circular flowing-water fallback icon (used only if PE icon resource
/// is unavailable, e.g. inside test harnesses without `.res` linked).
fn create_procedural_fallback_icon(size: i32) -> Option<HICON> {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    unsafe {
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let color_bmp: HBITMAP =
            CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        if bits.is_null() {
            let _ = DeleteObject(color_bmp);
            return None;
        }

        let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, (size * size) as usize);
        let half = (size as f32 - 1.0) * 0.5;
        let radius = size as f32 * 0.445;

        for y in 0..size {
            for x in 0..size {
                let nx = (x as f32 - half) / radius;
                let ny = (y as f32 - half) / radius;
                let dist = (nx * nx + ny * ny).sqrt();
                let orb_a = ((1.0 - dist) * radius + 0.5).clamp(0.0, 1.0);
                if orb_a <= 0.001 {
                    pixels[(y * size + x) as usize] = 0;
                    continue;
                }

                // Two sweeping S-wave transparent flow channels matching assets/tinyflow-icon.svg
                let wave_top = -0.18 + 0.24 * (nx * 2.1 - 0.25).sin();
                let wave_bot = 0.42 - 0.12 * (nx * 1.8 - 0.4).cos();

                let gap_top = ((ny - wave_top).abs() - 0.10).clamp(0.0, 1.0);
                let in_upper_gap = nx > -0.78 && (ny - wave_top).abs() < 0.11;
                let in_lower_gap = nx > -0.20 && (ny - wave_bot).abs() < 0.13;

                let mut alpha = orb_a;
                if in_upper_gap {
                    let edge = ((ny - wave_top).abs() / 0.11).clamp(0.0, 1.0);
                    alpha *= ((edge - 0.78) / 0.22).clamp(0.0, 1.0);
                }
                if in_lower_gap {
                    let edge = ((ny - wave_bot).abs() / 0.13).clamp(0.0, 1.0);
                    alpha *= ((edge - 0.78) / 0.22).clamp(0.0, 1.0);
                }
                let _ = gap_top;

                if alpha <= 0.004 {
                    pixels[(y * size + x) as usize] = 0;
                    continue;
                }

                // Edge-family cobalt -> electric azure -> luminous mint gradient
                let (r, g, b) = if ny < wave_top {
                    let t = ((nx + 1.0) * 0.5).clamp(0.0, 1.0);
                    (
                        2.0 + t * 145.0,
                        136.0 + t * 110.0,
                        199.0 + t * 14.0,
                    )
                } else if ny < wave_bot || nx <= -0.20 {
                    let t = ((nx + 1.0) * 0.5).clamp(0.0, 1.0);
                    (
                        7.0 + t * 49.0,
                        66.0 + t * 160.0,
                        158.0 + t * 90.0,
                    )
                } else {
                    let t = ((nx + 0.5) * 0.65).clamp(0.0, 1.0);
                    (
                        5.0 + t * 29.0,
                        36.0 + t * 132.0,
                        102.0 + t * 142.0,
                    )
                };

                let a = (alpha * 255.0).round() as u32;
                let rr = r.clamp(0.0, 255.0).round() as u32;
                let gg = g.clamp(0.0, 255.0).round() as u32;
                let bb = b.clamp(0.0, 255.0).round() as u32;
                pixels[(y * size + x) as usize] = (a << 24) | (rr << 16) | (gg << 8) | bb;
            }
        }

        let mask_bmp = CreateBitmap(size, size, 1, 1, None);
        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let icon = CreateIconIndirect(&info).ok();
        let _ = DeleteObject(color_bmp);
        let _ = DeleteObject(mask_bmp);
        icon
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_icon_bgra_has_transparent_corners_and_opaque_wave() {
        let size = 64u32;
        let bgra = render_app_icon_bgra(size).expect("render_app_icon_bgra must succeed");
        assert_eq!(bgra.len(), (size * size * 4) as usize);
        // Top-left corner (0,0) lies outside the circular orb -> transparent
        assert_eq!(bgra[3], 0, "corner pixel should be transparent");
        // Upper crest around (32, 12) lies inside the luminous mint-aqua wave -> opaque
        let crest_idx = ((12 * size + 32) * 4) as usize;
        assert!(
            bgra[crest_idx + 3] > 200,
            "upper wave crest should be opaque, got alpha={}",
            bgra[crest_idx + 3]
        );
    }
}
