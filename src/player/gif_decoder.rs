use windows::core::{w, Result, HSTRING, PROPVARIANT};
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICBitmapDecoder, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

use super::decoder::VideoColorSpace;
use super::gpu::GpuContext;

/// Zero-dependency Windows 11 native WIC animated image decoder (`.gif` and animated `.webp`).
/// Composites delta/disposal frames into a full-size opaque BGRA canvas and uploads directly to
/// a reusable `DXGI_FORMAT_B8G8R8A8_UNORM` D3D11 texture for DirectComposition presentation.
pub struct WicAnimDecoder {
    factory: IWICImagingFactory,
    decoder: IWICBitmapDecoder,
    frame_count: u32,
    next_frame: u32,
    pub width: u32,
    pub height: u32,
    pub native_fps: f32,
    canvas: Vec<u8>,
    prev_canvas: Vec<u8>,
    last_disposal: u8,
    last_rect: (u32, u32, u32, u32),
    texture: Option<ID3D11Texture2D>,
    eof_reached: bool,
}

impl WicAnimDecoder {
    pub fn open(path: &str, gpu: &GpuContext) -> Result<Self> {
        unsafe {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let hpath = HSTRING::from(path);
            let decoder = factory.CreateDecoderFromFilename(
                &hpath,
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )?;
            let frame_count = decoder.GetFrameCount()?;
            if frame_count == 0 {
                return Err(windows::core::Error::from_win32());
            }

            // Read logical screen dimensions from GIF global metadata when present, else frame 0.
            let (mut width, mut height) = (0u32, 0u32);
            if let Ok(meta) = decoder.GetMetadataQueryReader() {
                width = read_meta_u32(&meta, w!("/logscrdesc/Width")).unwrap_or(0);
                height = read_meta_u32(&meta, w!("/logscrdesc/Height")).unwrap_or(0);
            }
            if width == 0 || height == 0 {
                let f0 = decoder.GetFrame(0)?;
                f0.GetSize(&mut width, &mut height)?;
            }
            width = (width & !1).max(2);
            height = (height & !1).max(2);

            // Estimate natural FPS from the first up to 16 frames' GIF delay metadata (in 10ms units).
            let sample_n = frame_count.min(16);
            let mut total_ms = 0.0f32;
            let mut counted = 0u32;
            for i in 0..sample_n {
                if let Ok(f) = decoder.GetFrame(i) {
                    if let Ok(meta) = f.GetMetadataQueryReader() {
                        if let Some(d10) = read_meta_u32(&meta, w!("/grctlext/Delay")) {
                            let ms = if d10 <= 1 { 100.0 } else { d10 as f32 * 10.0 };
                            total_ms += ms;
                            counted += 1;
                        }
                    }
                }
            }
            let native_fps = if counted > 0 && total_ms > 0.0 {
                (1000.0 / (total_ms / counted as f32)).clamp(1.0, 60.0)
            } else if frame_count > 1 {
                12.0
            } else {
                1.0
            };

            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut tex = None;
            gpu.device.CreateTexture2D(&desc, None, Some(&mut tex))?;

            let buf_len = (width as usize) * (height as usize) * 4;
            Ok(Self {
                factory,
                decoder,
                frame_count,
                next_frame: 0,
                width,
                height,
                native_fps,
                canvas: vec![0u8; buf_len],
                prev_canvas: vec![0u8; buf_len],
                last_disposal: 0,
                last_rect: (0, 0, width, height),
                texture: tex,
                eof_reached: false,
            })
        }
    }

    pub fn take_eof_reached(&mut self) -> bool {
        std::mem::take(&mut self.eof_reached)
    }

    pub fn seek_to_start(&mut self) {
        self.next_frame = 0;
        self.last_disposal = 0;
        self.canvas.fill(0);
    }

    pub fn skip_one_frame(&mut self) {
        if self.frame_count <= 1 {
            return;
        }
        self.next_frame += 1;
        if self.next_frame >= self.frame_count {
            self.eof_reached = true;
            self.seek_to_start();
        }
    }

    /// Decodes and composites the next animation frame onto `self.texture` (BGRA opaque).
    pub fn read_next_texture(&mut self, gpu: &GpuContext) -> Result<Option<(ID3D11Texture2D, VideoColorSpace)>> {
        if self.frame_count == 0 {
            return Ok(None);
        }
        if self.next_frame >= self.frame_count {
            self.eof_reached = true;
            self.seek_to_start();
        }

        let idx = self.next_frame;
        if idx == 0 {
            self.canvas.fill(0);
            self.last_disposal = 0;
        } else {
            // Apply previous frame's GIF disposal rule before compositing the next frame.
            match self.last_disposal {
                2 => {
                    // Restore previous frame's sub-rect to background (black opaque)
                    let (lx, ly, lw, lh) = self.last_rect;
                    let w = self.width as usize;
                    for y in ly..(ly + lh).min(self.height) {
                        for x in lx..(lx + lw).min(self.width) {
                            let i = (y as usize * w + x as usize) * 4;
                            self.canvas[i..i + 4].copy_from_slice(&[0, 0, 0, 255]);
                        }
                    }
                }
                3 => {
                    self.canvas.copy_from_slice(&self.prev_canvas);
                }
                _ => {}
            }
        }

        unsafe {
            let frame = self.decoder.GetFrame(idx)?;
            let mut fw = 0u32;
            let mut fh = 0u32;
            frame.GetSize(&mut fw, &mut fh)?;

            let mut left = 0u32;
            let mut top = 0u32;
            let mut disposal = 0u8;
            if let Ok(meta) = frame.GetMetadataQueryReader() {
                left = read_meta_u32(&meta, w!("/imgdesc/Left")).unwrap_or(0);
                top = read_meta_u32(&meta, w!("/imgdesc/Top")).unwrap_or(0);
                disposal = read_meta_u32(&meta, w!("/grctlext/Disposal")).unwrap_or(0) as u8;
            }
            if disposal == 3 {
                self.prev_canvas.copy_from_slice(&self.canvas);
            }

            let conv = self.factory.CreateFormatConverter()?;
            conv.Initialize(
                &frame,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;

            let f_stride = fw * 4;
            let mut frame_buf = vec![0u8; (f_stride * fh) as usize];
            conv.CopyPixels(std::ptr::null(), f_stride, &mut frame_buf)?;

            let cw = self.width as usize;
            let ch = self.height as usize;
            for y in 0..fh as usize {
                let dy = top as usize + y;
                if dy >= ch {
                    break;
                }
                for x in 0..fw as usize {
                    let dx = left as usize + x;
                    if dx >= cw {
                        break;
                    }
                    let si = (y * fw as usize + x) * 4;
                    let di = (dy * cw + dx) * 4;
                    let a = frame_buf[si + 3];
                    if a == 255 {
                        self.canvas[di] = frame_buf[si];
                        self.canvas[di + 1] = frame_buf[si + 1];
                        self.canvas[di + 2] = frame_buf[si + 2];
                        self.canvas[di + 3] = 255;
                    } else if a > 0 {
                        let af = a as u32;
                        let inv = 255 - af;
                        self.canvas[di] = ((frame_buf[si] as u32 * af + self.canvas[di] as u32 * inv) / 255) as u8;
                        self.canvas[di + 1] = ((frame_buf[si + 1] as u32 * af + self.canvas[di + 1] as u32 * inv) / 255) as u8;
                        self.canvas[di + 2] = ((frame_buf[si + 2] as u32 * af + self.canvas[di + 2] as u32 * inv) / 255) as u8;
                        self.canvas[di + 3] = 255;
                    } else if idx == 0 {
                        // Opaque black base on frame 0 transparent pixels
                        self.canvas[di..di + 4].copy_from_slice(&[0, 0, 0, 255]);
                    }
                }
            }

            self.last_disposal = disposal;
            self.last_rect = (left, top, fw, fh);
            self.next_frame += 1;
            if self.next_frame >= self.frame_count {
                self.eof_reached = true;
                self.next_frame = 0;
            }

            let Some(ref tex) = self.texture else {
                return Ok(None);
            };
            gpu.context.UpdateSubresource(
                tex,
                0,
                None,
                self.canvas.as_ptr() as *const _,
                self.width * 4,
                0,
            );
            Ok(Some((tex.clone(), VideoColorSpace::Bt709Full)))
        }
    }
}

/// Decodes frame 0 of a GIF / animated WebP via Windows WIC and downscales to `<= max_w × max_h` BGRA.
pub fn extract_wic_thumbnail(path: &str, max_w: u32, max_h: u32) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let hpath = HSTRING::from(path);
        let decoder = factory
            .CreateDecoderFromFilename(
                &hpath,
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let mut w = 0u32;
        let mut h = 0u32;
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 {
            return None;
        }
        let conv = factory.CreateFormatConverter().ok()?;
        conv.Initialize(
            &frame,
            &GUID_WICPixelFormat32bppBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
        .ok()?;
        let mut raw = vec![0u8; (w * h * 4) as usize];
        conv.CopyPixels(std::ptr::null(), w * 4, &mut raw).ok()?;

        let scale = (max_w as f32 / w as f32).min(max_h as f32 / h as f32).min(1.0);
        let nw = ((w as f32 * scale).round() as u32).clamp(1, max_w);
        let nh = ((h as f32 * scale).round() as u32).clamp(1, max_h);
        let mut out = vec![0u8; (nw * nh * 4) as usize];
        for dy in 0..nh {
            let sy = ((dy as u64 * h as u64) / nh as u64).min((h - 1) as u64) as usize;
            for dx in 0..nw {
                let sx = ((dx as u64 * w as u64) / nw as u64).min((w - 1) as u64) as usize;
                let si = (sy * w as usize + sx) * 4;
                let di = (dy as usize * nw as usize + dx as usize) * 4;
                out[di] = raw[si];
                out[di + 1] = raw[si + 1];
                out[di + 2] = raw[si + 2];
                out[di + 3] = 255;
            }
        }
        Some((nw, nh, out))
    }
}

/// Lightweight check whether WIC can open `path` as a valid animated image (or GIF).
pub fn can_decode_wic_anim(path: &str) -> bool {
    unsafe {
        let Ok(factory): Result<IWICImagingFactory> =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
        else {
            return false;
        };
        let hpath = HSTRING::from(path);
        let Ok(dec) = factory.CreateDecoderFromFilename(
            &hpath,
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        ) else {
            return false;
        };
        dec.GetFrameCount().map(|n| n >= 1).unwrap_or(false)
    }
}

unsafe fn read_meta_u32(
    reader: &windows::Win32::Graphics::Imaging::IWICMetadataQueryReader,
    name: windows::core::PCWSTR,
) -> Option<u32> {
    let mut val = PROPVARIANT::default();
    reader.GetMetadataByName(name, &mut val).ok()?;
    let inner = &(*val.as_raw()).Anonymous.Anonymous;
    // VT_UI1=17, VT_UI2=18, VT_UI4=19, VT_I2=2, VT_I4=3
    match inner.vt {
        17 => Some(inner.Anonymous.bVal as u32),
        18 => Some(inner.Anonymous.uiVal as u32),
        19 => Some(inner.Anonymous.ulVal),
        2 => Some(inner.Anonymous.iVal.max(0) as u32),
        3 => Some(inner.Anonymous.lVal.max(0) as u32),
        _ => None,
    }
}
