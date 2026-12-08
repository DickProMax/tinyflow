use windows::core::{GUID, HSTRING, Interface, Result, PROPVARIANT};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFAttributes, IMFDXGIBuffer, IMFMediaType, IMFSample, IMFSourceReader,
    MFCreateAttributes, MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Video,
    MFVideoFormat_NV12, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE,
    MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_D3D_MANAGER,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MFVideoArea,
};

use super::gpu::GpuContext;

pub struct DecodedFrame {
    /// Kept alive so the D3D11VA decoder does not recycle the texture slice before Present completes.
    pub _sample: IMFSample,
    pub texture: ID3D11Texture2D,
    pub subresource_index: u32,
    pub display_width: u32,
    pub display_height: u32,
    pub _timestamp_hns: i64,
    pub is_hw_decode: bool,
    pub _format_changed: bool,
}

/// Zero-dependency Media Foundation video-only hardware decoder.
/// Explicitly disables audio streams so WASAPI / audio decoders are never initialized.
pub struct VideoDecoder {
    reader: IMFSourceReader,
    pub width: u32,
    pub height: u32,
    pub native_fps: f32,
    pub last_hw_decode: bool,
    sw_upload_tex: Option<ID3D11Texture2D>,
    sw_upload_w: u32,
    sw_upload_h: u32,
}

impl VideoDecoder {
    pub fn open(path: &str, gpu: &GpuContext) -> Result<Self> {
        unsafe {
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 4)?;
            let attrs = attrs.unwrap();
            attrs.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &gpu.dxgi_manager)?;
            attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;

            let url = HSTRING::from(path);
            let reader = MFCreateSourceReaderFromURL(&url, &attrs)?;

            // Physical audio stream exclusion: zero audio decoder, zero WASAPI session.
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, true)?;

            // Negotiate native hardware NV12 output.
            let out_type: IMFMediaType = MFCreateMediaType()?;
            out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            reader.SetCurrentMediaType(
                MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                None,
                &out_type,
            )?;

            let (width, height, native_fps) = read_media_metrics(&reader);

            Ok(Self {
                reader,
                width,
                height,
                native_fps,
                last_hw_decode: true,
                sw_upload_tex: None,
                sw_upload_w: 0,
                sw_upload_h: 0,
            })
        }
    }

    /// Reads the next video frame; seamlessly loops back to timestamp 0 at EOF (no pre-buffering).
    pub fn read_next_frame(&mut self, gpu: &GpuContext) -> Result<Option<DecodedFrame>> {
        let mut looped_once = false;
        let mut format_changed = false;

        loop {
            let mut flags = 0u32;
            let mut timestamp = 0i64;
            let mut sample: Option<IMFSample> = None;

            unsafe {
                self.reader.ReadSample(
                    MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut timestamp),
                    Some(&mut sample),
                )?;
            }

            if (flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0 {
                let (w, h, fps) = read_media_metrics(&self.reader);
                self.width = w;
                self.height = h;
                self.native_fps = fps;
                format_changed = true;
            }

            if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                if looped_once {
                    return Ok(None);
                }
                looped_once = true;
                self.seek_to_start()?;
                continue;
            }

            let Some(sample) = sample else {
                continue;
            };

            let buffer = unsafe { sample.GetBufferByIndex(0)? };

            // Primary fast path: zero-copy D3D11VA hardware surface in VRAM.
            if let Ok(dxgi_buf) = buffer.cast::<IMFDXGIBuffer>() {
                let mut raw_tex: *mut std::ffi::c_void = std::ptr::null_mut();
                unsafe {
                    dxgi_buf.GetResource(&ID3D11Texture2D::IID, &mut raw_tex)?;
                }
                if !raw_tex.is_null() {
                    let texture = unsafe { ID3D11Texture2D::from_raw(raw_tex) };
                    let subresource_index = unsafe { dxgi_buf.GetSubresourceIndex()? };
                    self.last_hw_decode = true;

                    return Ok(Some(DecodedFrame {
                        _sample: sample,
                        texture,
                        subresource_index,
                        display_width: self.width,
                        display_height: self.height,
                        _timestamp_hns: timestamp,
                        is_hw_decode: true,
                        _format_changed: format_changed,
                    }));
                }
            }

            // Fallback path: codec was decoded in software on CPU; upload NV12 once to D3D11 texture.
            self.last_hw_decode = false;
            if let Some(tex) = self.upload_software_nv12(gpu, &buffer)? {
                return Ok(Some(DecodedFrame {
                    _sample: sample,
                    texture: tex,
                    subresource_index: 0,
                    display_width: self.width,
                    display_height: self.height,
                    _timestamp_hns: timestamp,
                    is_hw_decode: false,
                    _format_changed: format_changed,
                }));
            }
        }
    }

    /// Reads and discards one frame without presenting (used when dropping FPS on battery).
    pub fn skip_one_frame(&mut self) -> Result<()> {
        let mut flags = 0u32;
        let mut timestamp = 0i64;
        let mut sample: Option<IMFSample> = None;
        unsafe {
            self.reader.ReadSample(
                MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                0,
                None,
                Some(&mut flags),
                Some(&mut timestamp),
                Some(&mut sample),
            )?;
        }
        if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
            self.seek_to_start()?;
        }
        Ok(())
    }

    pub fn seek_to_start(&mut self) -> Result<()> {
        let zero = PROPVARIANT::from(0i64);
        unsafe {
            self.reader.SetCurrentPosition(&GUID::zeroed(), &zero)?;
        }
        Ok(())
    }

    fn upload_software_nv12(
        &mut self,
        gpu: &GpuContext,
        buffer: &windows::Win32::Media::MediaFoundation::IMFMediaBuffer,
    ) -> Result<Option<ID3D11Texture2D>> {
        let w = (self.width & !1).max(2);
        let h = (self.height & !1).max(2);

        if self.sw_upload_tex.is_none() || self.sw_upload_w != w || self.sw_upload_h != h {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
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
            unsafe {
                gpu.device.CreateTexture2D(&desc, None, Some(&mut tex))?;
            }
            self.sw_upload_tex = tex;
            self.sw_upload_w = w;
            self.sw_upload_h = h;
        }

        let Some(ref tex) = self.sw_upload_tex else {
            return Ok(None);
        };

        unsafe {
            if let Ok(buf2d) = buffer.cast::<IMF2DBuffer>() {
                let mut scanline0 = std::ptr::null_mut();
                let mut pitch = 0i32;
                if buf2d.Lock2D(&mut scanline0, &mut pitch).is_ok() {
                    if pitch > 0 && !scanline0.is_null() {
                        gpu.context.UpdateSubresource(
                            tex,
                            0,
                            None,
                            scanline0 as *const _,
                            pitch as u32,
                            0,
                        );
                    }
                    let _ = buf2d.Unlock2D();
                    return Ok(Some(tex.clone()));
                }
            }

            let mut ptr = std::ptr::null_mut();
            let mut cur_len = 0u32;
            if buffer.Lock(&mut ptr, None, Some(&mut cur_len)).is_ok() {
                let expected = (w * h * 3 / 2) as u32;
                if cur_len >= expected && !ptr.is_null() {
                    gpu.context
                        .UpdateSubresource(tex, 0, None, ptr as *const _, w, 0);
                }
                let _ = buffer.Unlock();
                return Ok(Some(tex.clone()));
            }
        }

        Ok(None)
    }
}

fn read_media_metrics(reader: &IMFSourceReader) -> (u32, u32, f32) {
    unsafe {
        let Ok(mt) = reader.GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32) else {
            return (1920, 1080, 30.0);
        };

        let mut width = 1920u32;
        let mut height = 1080u32;
        if let Ok(packed) = mt.GetUINT64(&MF_MT_FRAME_SIZE) {
            width = (packed >> 32) as u32;
            height = (packed & 0xFFFF_FFFF) as u32;
        }

        // Respect display aperture if codec pads height (e.g., 1088 -> 1080).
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
            if area.Area.cx > 0 && area.Area.cy > 0 {
                width = area.Area.cx as u32;
                height = area.Area.cy as u32;
            }
        }

        let mut fps = 30.0f32;
        if let Ok(packed_fps) = mt.GetUINT64(&MF_MT_FRAME_RATE) {
            let num = (packed_fps >> 32) as u32;
            let den = (packed_fps & 0xFFFF_FFFF) as u32;
            if num > 0 && den > 0 {
                fps = (num as f32 / den as f32).clamp(1.0, 240.0);
            }
        }

        (width.max(2), height.max(2), fps)
    }
}
