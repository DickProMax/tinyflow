use windows::core::{w, Interface};
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_POINT_2F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory1, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_FEATURE,
    DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_LIGHT, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_RANGE,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGISurface};

use super::*;

#[repr(C)]
#[derive(Default)]
struct SystemTimeW {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLocalTime(lp_system_time: *mut SystemTimeW);
}

fn query_local_clock() -> SystemTimeW {
    let mut st = SystemTimeW::default();
    unsafe {
        GetLocalTime(&mut st);
    }
    st
}

impl DirectCompPresenter {
    /// Repaints the optional translucent screensaver clock surface ONLY when the local minute
    /// changes (~20 ns no-op otherwise; zero idle timers, zero retained D2D heap).
    pub(super) fn refresh_screensaver_clock(&mut self, gpu: &GpuContext, commit_now: bool) {
        let Some(ref surface) = self.ss_clock_surface else {
            return;
        };
        let (cw, ch) = self.ss_clock_dims;
        if cw < 64 || ch < 32 {
            return;
        }
        let now = query_local_clock();
        let min_key = ((now.day as u32) << 16) | ((now.hour as u32) << 8) | (now.minute as u32);
        if self.ss_clock_last_min == Some(min_key) {
            return;
        }
        self.ss_clock_last_min = Some(min_key);

        let time_str = format!("{:02}:{:02}", now.hour, now.minute);
        let weekday = match now.day_of_week {
            0 => "Sun",
            1 => "Mon",
            2 => "Tue",
            3 => "Wed",
            4 => "Thu",
            5 => "Fri",
            _ => "Sat",
        };
        let date_str = format!("{:04}-{:02}-{:02}  {}", now.year, now.month, now.day, weekday);

        unsafe {
            let Ok(dxgi_device) = gpu.device.cast::<IDXGIDevice>() else {
                return;
            };
            let Ok(d2d_factory) =
                D2D1CreateFactory::<ID2D1Factory1>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
            else {
                return;
            };
            let Ok(d2d_device) = d2d_factory.CreateDevice(&dxgi_device) else {
                return;
            };
            let Ok(dc) = d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE) else {
                return;
            };
            dc.SetDpi(96.0, 96.0);
            let Ok(dwrite) = DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED)
            else {
                return;
            };

            let mut offset = POINT::default();
            let Ok(dxgi_surf) = surface.BeginDraw::<IDXGISurface>(None, &mut offset) else {
                return;
            };
            let bmp_props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            };
            if let Ok(bmp) = dc.CreateBitmapFromDxgiSurface(&dxgi_surf, Some(&bmp_props)) {
                dc.SetTarget(&bmp);
                dc.BeginDraw();
                dc.Clear(Some(&D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.0,
                }));

                let scale = ch as f32 / 184.0;
                let ox = offset.x as f32;
                let oy = offset.y as f32;
                let wf = cw as f32;

                if let (Ok(shadow_brush), Ok(time_brush), Ok(date_brush)) = (
                    dc.CreateSolidColorBrush(
                        &D2D1_COLOR_F {
                            r: 0.0,
                            g: 0.0,
                            b: 0.0,
                            a: 0.22,
                        },
                        None,
                    ),
                    dc.CreateSolidColorBrush(
                        &D2D1_COLOR_F {
                            r: 1.0,
                            g: 1.0,
                            b: 1.0,
                            a: 0.94,
                        },
                        None,
                    ),
                    dc.CreateSolidColorBrush(
                        &D2D1_COLOR_F {
                            r: 1.0,
                            g: 1.0,
                            b: 1.0,
                            a: 0.80,
                        },
                        None,
                    ),
                ) {
                    let time_w: Vec<u16> = time_str.encode_utf16().collect();
                    let date_w: Vec<u16> = date_str.encode_utf16().collect();
                    if let Ok(time_fmt) = dwrite.CreateTextFormat(
                        w!("Segoe UI Variable Display"),
                        None,
                        DWRITE_FONT_WEIGHT_SEMI_BOLD,
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        (104.0 * scale).clamp(48.0, 210.0),
                        w!(""),
                    ) {
                        let _ = time_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
                        let _ = time_fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
                        if let Ok(layout) =
                            dwrite.CreateTextLayout(&time_w, &time_fmt, wf, ch as f32)
                        {
                            if let Ok(typo) = dwrite.CreateTypography() {
                                let _ = typo.AddFontFeature(DWRITE_FONT_FEATURE {
                                    nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
                                    parameter: 1,
                                });
                                let _ = layout.SetTypography(
                                    &typo,
                                    DWRITE_TEXT_RANGE {
                                        startPosition: 0,
                                        length: time_w.len() as u32,
                                    },
                                );
                            }
                            let sy = (1.6 * scale).max(1.0);
                            dc.DrawTextLayout(
                                D2D_POINT_2F { x: ox, y: oy + sy },
                                &layout,
                                &shadow_brush,
                                D2D1_DRAW_TEXT_OPTIONS_NONE,
                            );
                            dc.DrawTextLayout(
                                D2D_POINT_2F { x: ox, y: oy },
                                &layout,
                                &time_brush,
                                D2D1_DRAW_TEXT_OPTIONS_NONE,
                            );
                        }
                    }

                    if let Ok(date_fmt) = dwrite.CreateTextFormat(
                        w!("Segoe UI Variable Text"),
                        None,
                        DWRITE_FONT_WEIGHT_LIGHT,
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        (24.0 * scale).clamp(13.0, 48.0),
                        w!(""),
                    ) {
                        let _ = date_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
                        let _ = date_fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
                        if let Ok(layout) =
                            dwrite.CreateTextLayout(&date_w, &date_fmt, wf, ch as f32)
                        {
                            let date_y = oy + 128.0 * scale;
                            let sy = (2.0 * scale).max(1.0);
                            dc.DrawTextLayout(
                                D2D_POINT_2F { x: ox, y: date_y + sy },
                                &layout,
                                &shadow_brush,
                                D2D1_DRAW_TEXT_OPTIONS_NONE,
                            );
                            dc.DrawTextLayout(
                                D2D_POINT_2F { x: ox, y: date_y },
                                &layout,
                                &date_brush,
                                D2D1_DRAW_TEXT_OPTIONS_NONE,
                            );
                        }
                    }
                }
                let _ = dc.EndDraw(None, None);
            }
            let _ = surface.EndDraw();
            if commit_now {
                let _ = gpu.dcomp.Commit();
            }
        }
    }

}
