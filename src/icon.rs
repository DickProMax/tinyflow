use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO};

/// Procedurally creates a crisp 32x32 ARGB icon for TinyFlow (no external .ico required).
pub fn create_app_icon() -> Option<HICON> {
    const SIZE: i32 = 32;
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: SIZE,
            biHeight: -SIZE, // top-down DIB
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

        let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, (SIZE * SIZE) as usize);
        let half = (SIZE as f32 - 1.0) * 0.5;
        let radius = 12.8f32;
        let corner = 7.2f32;

        for y in 0..SIZE {
            for x in 0..SIZE {
                let fx = x as f32 - half;
                let fy = y as f32 - half;

                // Signed distance to a rounded square (Fluent squircle feel)
                let qx = fx.abs() - (radius - corner);
                let qy = fy.abs() - (radius - corner);
                let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
                let inside = qx.max(qy).min(0.0);
                let sd = outside + inside - corner;

                let alpha_f = (0.7 - sd).clamp(0.0, 1.0);
                if alpha_f <= 0.001 {
                    pixels[(y * SIZE + x) as usize] = 0;
                    continue;
                }

                // Deep oceanic slate-to-teal gradient background
                let t = ((x + y) as f32 / (2.0 * SIZE as f32)).clamp(0.0, 1.0);
                let mut r = 13.0 + t * 14.0;
                let mut g = 34.0 + t * 56.0;
                let mut b = 52.0 + t * 78.0;

                // Subtle rim highlight
                if sd > -1.4 {
                    let rim = ((sd + 1.4) / 1.4).clamp(0.0, 1.0) * 0.35;
                    r += (130.0 - r) * rim;
                    g += (220.0 - g) * rim;
                    b += (255.0 - b) * rim;
                }

                // Two flowing cyan/mint sine ribbons inside ("TinyFlow")
                let nx = fx / radius;
                let ny = fy / radius;
                let wave1 = (nx * 2.5 - 0.3).sin() * 0.28 - 0.14;
                let wave2 = (nx * 2.5 + 0.9).sin() * 0.24 + 0.24;

                let d1 = (ny - wave1).abs();
                let d2 = (ny - wave2).abs();
                let mask_inner = ((-sd - 2.2) / 2.0).clamp(0.0, 1.0);

                let stroke1 = ((0.16 - d1) / 0.10).clamp(0.0, 1.0) * mask_inner;
                let stroke2 = ((0.13 - d2) / 0.09).clamp(0.0, 1.0) * mask_inner * 0.78;

                // Cyan primary ribbon
                r = r + (92.0 - r) * stroke1;
                g = g + (235.0 - g) * stroke1;
                b = b + (255.0 - b) * stroke1;

                // Soft seafoam secondary ribbon
                r = r + (140.0 - r) * stroke2;
                g = g + (250.0 - g) * stroke2;
                b = b + (220.0 - b) * stroke2;

                let a = (alpha_f * 255.0).round() as u32;
                let rr = r.clamp(0.0, 255.0).round() as u32;
                let gg = g.clamp(0.0, 255.0).round() as u32;
                let bb = b.clamp(0.0, 255.0).round() as u32;
                // BGRA little-endian u32
                pixels[(y * SIZE + x) as usize] = (a << 24) | (rr << 16) | (gg << 8) | bb;
            }
        }

        let mask_bmp = CreateBitmap(SIZE, SIZE, 1, 1, None);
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
