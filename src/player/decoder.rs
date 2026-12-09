use std::path::Path;

use windows::core::{GUID, HSTRING, Interface, Result, PROPVARIANT};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_TYPE, DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601,
    DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020,
    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P2020, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_SAMPLE_DESC,
};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFAttributes, IMFDXGIBuffer, IMFMediaType, IMFSample, IMFSourceReader,
    MFCreateAttributes, MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Video,
    MFNominalRange_0_255, MFShutdown, MFStartup, MFVideoArea, MFVideoFormat_MJPG,
    MFVideoFormat_NV12, MFVideoFormat_P010, MFVideoFormat_RGB32, MFVideoTransFunc_2084,
    MFVideoTransFunc_HLG, MFVideoTransferMatrix_BT2020_10, MFVideoTransferMatrix_BT2020_12,
    MFVideoTransferMatrix_BT601, MFSTARTUP_LITE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_ROTATION, MF_MT_YUV_MATRIX,
    MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_D3D_MANAGER,
    MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
};

use super::gif_decoder::WicAnimDecoder;
use super::gpu::GpuContext;
use super::probe;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoColorSpace {
    Bt709Studio,
    Bt709Full,
    Bt601Studio,
    Bt601Full,
    Bt2020Sdr,
    Bt2020Hdr10,
}

impl VideoColorSpace {
    pub fn to_dxgi_ycbcr(self) -> DXGI_COLOR_SPACE_TYPE {
        match self {
            Self::Bt709Studio => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
            Self::Bt709Full => DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
            Self::Bt601Studio => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
            Self::Bt601Full => DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601,
            Self::Bt2020Sdr => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P2020,
            Self::Bt2020Hdr10 => DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020,
        }
    }

    pub fn is_hdr(self) -> bool {
        self == Self::Bt2020Hdr10
    }
}

pub struct DecodedFrame {
    /// Kept alive so the D3D11VA decoder does not recycle the texture slice before Present completes.
    pub _sample: Option<IMFSample>,
    pub texture: ID3D11Texture2D,
    pub subresource_index: u32,
    pub display_offset_x: u32,
    pub display_offset_y: u32,
    pub display_width: u32,
    pub display_height: u32,
    pub par_num: u32,
    pub par_den: u32,
    pub color_space: VideoColorSpace,
    pub _timestamp_hns: i64,
    pub is_hw_decode: bool,
    pub _format_changed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputPixelFormat {
    Nv12,
    P010,
    Bgra,
}

impl OutputPixelFormat {
    fn dxgi_format(self) -> DXGI_FORMAT {
        match self {
            Self::Nv12 => DXGI_FORMAT_NV12,
            Self::P010 => DXGI_FORMAT_P010,
            Self::Bgra => DXGI_FORMAT_B8G8R8A8_UNORM,
        }
    }
}

/// Zero-dependency Media Foundation + Windows WIC video/animation decoder.
/// Explicitly disables audio streams so WASAPI / audio decoders are never initialized.
/// Supports MP4, QuickTime MOV (including 10-bit HEVC/HLG, 4:2:2, MJPEG & RGB32), MKV, WebM,
/// WMV, AVI, MPEG-TS, plus native WIC animated GIF & WebP via a multi-tier hardware-first cascade.
pub struct VideoDecoder {
    reader: Option<IMFSourceReader>,
    wic: Option<WicAnimDecoder>,
    source_path: String,
    stream_index: u32,
    tier_hw: bool,
    tier_adv_vp: bool,
    tier_allow_vp: bool,
    output_fmt: OutputPixelFormat,
    pub offset_x: u32,
    pub offset_y: u32,
    pub width: u32,
    pub height: u32,
    pub par_num: u32,
    pub par_den: u32,
    pub native_fps: f32,
    fps_needs_sample_refine: bool,
    pub color_space: VideoColorSpace,
    pub last_hw_decode: bool,
    eof_reached: bool,
    sw_upload_tex: Option<ID3D11Texture2D>,
    sw_upload_fmt: DXGI_FORMAT,
    sw_upload_w: u32,
    sw_upload_h: u32,
    sw_pack_buf: Vec<u8>,
}

impl VideoDecoder {
    pub fn open(path: &str, gpu: &GpuContext) -> Result<Self> {
        // Native Windows WIC path for animated GIF & animated WebP (zero external libraries).
        if probe::is_wic_animation_file(Path::new(path)) {
            if let Ok(wic) = WicAnimDecoder::open(path, gpu) {
                return Ok(Self {
                    reader: None,
                    width: wic.width,
                    height: wic.height,
                    native_fps: wic.native_fps,
                    wic: Some(wic),
                    source_path: path.to_string(),
                    stream_index: 0,
                    tier_hw: false,
                    tier_adv_vp: false,
                    tier_allow_vp: false,
                    output_fmt: OutputPixelFormat::Bgra,
                    offset_x: 0,
                    offset_y: 0,
                    par_num: 1,
                    par_den: 1,
                    fps_needs_sample_refine: false,
                    color_space: VideoColorSpace::Bt709Full,
                    last_hw_decode: false,
                    eof_reached: false,
                    sw_upload_tex: None,
                    sw_upload_fmt: DXGI_FORMAT_B8G8R8A8_UNORM,
                    sw_upload_w: 0,
                    sw_upload_h: 0,
                    sw_pack_buf: Vec::new(),
                });
            }
        }

        // Tier 1: Pure zero-copy D3D11VA hardware fast path (keeps 0-shader MPO for standard MP4 & MOV).
        if let Ok(Some(dec)) = Self::open_tier(path, Some(gpu), false, false) {
            return Ok(dec);
        }
        // Tier 2: D3D11VA + GPU MF Advanced Video Processing (handles rotated MOV, 10-bit SDR/HLG,
        // 4:2:2, MJPEG, YUY2, and RGB32/PNG MOV on GPU).
        if let Ok(Some(dec)) = Self::open_tier(path, Some(gpu), true, true) {
            return Ok(dec);
        }
        // Tier 3: Software decode + Video Processing fallback (handles legacy/exotic codecs
        // that refuse `MF_SOURCE_READER_D3D_MANAGER`).
        match Self::open_tier(path, None, false, true)? {
            Some(dec) => Ok(dec),
            None => Err(windows::core::Error::from_win32()),
        }
    }

    fn open_tier(
        path: &str,
        gpu: Option<&GpuContext>,
        advanced_vp: bool,
        allow_vp_and_rgb: bool,
    ) -> Result<Option<Self>> {
        unsafe {
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 5)?;
            let attrs = attrs.unwrap();
            if let Some(gpu) = gpu {
                attrs.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &gpu.dxgi_manager)?;
                attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            }
            if advanced_vp {
                let _ = attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1);
            } else if allow_vp_and_rgb {
                let _ = attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1);
            }

            let url = HSTRING::from(path);
            let reader = MFCreateSourceReaderFromURL(&url, &attrs)?;

            // Physical audio stream exclusion + smart video track selection (skips single-frame
            // attached cover art tracks in MKV/MOV/MP4 when a real video stream is present!).
            let stream_index = select_best_video_stream(&reader);
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(stream_index, true)?;

            // Inspect native media type for HDR10/HLG color space & QuickTime MOV rotation metadata.
            let native_mt = reader.GetNativeMediaType(stream_index, 0).ok();
            let native_cs = native_mt
                .as_ref()
                .map(|mt| detect_color_space(mt))
                .unwrap_or(VideoColorSpace::Bt709Studio);
            let native_rot = native_mt
                .as_ref()
                .and_then(|mt| mt.GetUINT32(&MF_MT_VIDEO_ROTATION).ok())
                .unwrap_or(0)
                % 360;
            let native_size = native_mt
                .as_ref()
                .and_then(|mt| mt.GetUINT64(&MF_MT_FRAME_SIZE).ok());

            // If a QuickTime `.mov` carries non-zero rotation (90/180/270 deg), defer from Tier 1
            // to Tier 2 so the GPU MF Video Processor automatically rotates frames upright!
            if !allow_vp_and_rgb && native_rot != 0 {
                return Ok(None);
            }

            // Negotiate pixel format in priority order:
            // - HDR10/HLG prefers P010 -> NV12 -> (RGB32 if allowed)
            // - Standard SDR prefers NV12 -> P010 (for 10-bit SDR MOV!) -> (RGB32 if allowed)
            let mut candidates: Vec<(GUID, OutputPixelFormat)> = Vec::with_capacity(3);
            if native_cs.is_hdr() {
                candidates.push((MFVideoFormat_P010, OutputPixelFormat::P010));
                candidates.push((MFVideoFormat_NV12, OutputPixelFormat::Nv12));
            } else {
                candidates.push((MFVideoFormat_NV12, OutputPixelFormat::Nv12));
                candidates.push((MFVideoFormat_P010, OutputPixelFormat::P010));
            }
            if allow_vp_and_rgb {
                candidates.push((MFVideoFormat_RGB32, OutputPixelFormat::Bgra));
            }

            let mut negotiated: Option<OutputPixelFormat> = None;
            let mut last_err = None;
            for (subtype, fmt) in candidates {
                let out_type: IMFMediaType = MFCreateMediaType()?;
                out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                out_type.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
                if allow_vp_and_rgb && native_rot != 0 {
                    // Request upright output from MF Video Processor for rotated QuickTime MOVs.
                    let _ = out_type.SetUINT32(&MF_MT_VIDEO_ROTATION, 0);
                    if (native_rot == 90 || native_rot == 270) && native_size.is_some() {
                        let packed = native_size.unwrap();
                        let nw = ((packed >> 32) as u32).max(2);
                        let nh = ((packed & 0xFFFF_FFFF) as u32).max(2);
                        let _ = out_type.SetUINT64(
                            &MF_MT_FRAME_SIZE,
                            ((nh as u64) << 32) | (nw as u64),
                        );
                    }
                }
                match reader.SetCurrentMediaType(stream_index, None, &out_type) {
                    Ok(()) => {
                        negotiated = Some(fmt);
                        break;
                    }
                    Err(e) => {
                        // Retry without rotation hint if this MFT rejected explicit rotation size
                        if allow_vp_and_rgb && native_rot != 0 {
                            let plain: IMFMediaType = MFCreateMediaType()?;
                            plain.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                            plain.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
                            if reader
                                .SetCurrentMediaType(stream_index, None, &plain)
                                .is_ok()
                            {
                                negotiated = Some(fmt);
                                break;
                            }
                        }
                        last_err = Some(e);
                    }
                }
            }

            let Some(output_fmt) = negotiated else {
                return Err(last_err.unwrap_or_else(windows::core::Error::from_win32));
            };

            let m = read_media_metrics(&reader, stream_index, native_cs);

            Ok(Some(Self {
                reader: Some(reader),
                wic: None,
                source_path: path.to_string(),
                stream_index,
                tier_hw: gpu.is_some(),
                tier_adv_vp: advanced_vp,
                tier_allow_vp: allow_vp_and_rgb,
                output_fmt,
                offset_x: m.offset_x,
                offset_y: m.offset_y,
                width: m.width,
                height: m.height,
                par_num: m.par_num,
                par_den: m.par_den,
                native_fps: m.fps,
                fps_needs_sample_refine: m.fps_suspect,
                color_space: m.color_space,
                last_hw_decode: gpu.is_some(),
                eof_reached: false,
                sw_upload_tex: None,
                sw_upload_fmt: DXGI_FORMAT_NV12,
                sw_upload_w: 0,
                sw_upload_h: 0,
                sw_pack_buf: Vec::new(),
            }))
        }
    }

    /// Returns `true` (and resets the flag) if the stream reached end-of-file since the last check.
    pub fn take_eof_reached(&mut self) -> bool {
        if let Some(ref mut wic) = self.wic {
            return wic.take_eof_reached() || std::mem::take(&mut self.eof_reached);
        }
        std::mem::take(&mut self.eof_reached)
    }

    /// Reads the next video frame; seamlessly loops back to timestamp 0 at EOF (no pre-buffering).
    pub fn read_next_frame(&mut self, gpu: &GpuContext) -> Result<Option<DecodedFrame>> {
        if let Some(ref mut wic) = self.wic {
            return match wic.read_next_texture(gpu)? {
                Some((texture, color_space)) => Ok(Some(DecodedFrame {
                    _sample: None,
                    texture,
                    subresource_index: 0,
                    display_offset_x: 0,
                    display_offset_y: 0,
                    display_width: wic.width,
                    display_height: wic.height,
                    par_num: 1,
                    par_den: 1,
                    color_space,
                    _timestamp_hns: 0,
                    is_hw_decode: false,
                    _format_changed: false,
                })),
                None => Ok(None),
            };
        }

        let mut looped_once = false;
        let mut format_changed = false;
        let mut empty_reads = 0u32;

        loop {
            let mut flags = 0u32;
            let mut timestamp = 0i64;
            let mut sample: Option<IMFSample> = None;

            let Some(ref reader) = self.reader else {
                return Ok(None);
            };
            unsafe {
                reader.ReadSample(
                    self.stream_index,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut timestamp),
                    Some(&mut sample),
                )?;
            }

            if (flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0 {
                if let Some(ref reader) = self.reader {
                    let m = read_media_metrics(reader, self.stream_index, self.color_space);
                    self.offset_x = m.offset_x;
                    self.offset_y = m.offset_y;
                    self.width = m.width;
                    self.height = m.height;
                    self.par_num = m.par_num;
                    self.par_den = m.par_den;
                    self.native_fps = m.fps;
                    self.color_space = m.color_space;
                    format_changed = true;
                }
            }

            if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                self.eof_reached = true;
                if looped_once {
                    return Ok(None);
                }
                looped_once = true;
                if self.seek_to_start().is_err() {
                    // Containers lacking seek indexes (e.g. unindexed WebM/MKV/TS): seamlessly reopen.
                    self.reopen_mf_reader(gpu)?;
                }
                continue;
            }

            let Some(sample) = sample else {
                empty_reads += 1;
                if empty_reads >= 64 {
                    return Ok(None);
                }
                continue;
            };

            // QuickTime `.mov` headers sometimes report container timescale (e.g. 600/1) as
            // MF_MT_FRAME_RATE; refine native_fps from the actual sample duration when suspect.
            if self.fps_needs_sample_refine {
                if let Ok(dur_hns) = unsafe { sample.GetSampleDuration() } {
                    if dur_hns > 0 {
                        let sample_fps = (10_000_000.0f64 / dur_hns as f64) as f32;
                        if (1.0..=120.5).contains(&sample_fps) {
                            self.native_fps = sample_fps;
                        }
                    }
                }
                self.fps_needs_sample_refine = false;
            }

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
                        _sample: Some(sample),
                        texture,
                        subresource_index,
                        display_offset_x: self.offset_x,
                        display_offset_y: self.offset_y,
                        display_width: self.width,
                        display_height: self.height,
                        par_num: self.par_num,
                        par_den: self.par_den,
                        color_space: self.color_space,
                        _timestamp_hns: timestamp,
                        is_hw_decode: true,
                        _format_changed: format_changed,
                    }));
                }
            }

            // Fallback path: software decoded frame uploaded once to matching NV12 / P010 / BGRA texture.
            self.last_hw_decode = false;
            if let Some(tex) = self.upload_software_frame(gpu, &buffer)? {
                return Ok(Some(DecodedFrame {
                    _sample: Some(sample),
                    texture: tex,
                    subresource_index: 0,
                    display_offset_x: self.offset_x,
                    display_offset_y: self.offset_y,
                    display_width: self.width,
                    display_height: self.height,
                    par_num: self.par_num,
                    par_den: self.par_den,
                    color_space: self.color_space,
                    _timestamp_hns: timestamp,
                    is_hw_decode: false,
                    _format_changed: format_changed,
                }));
            }
        }
    }

    pub fn skip_one_frame(&mut self) -> Result<()> {
        if let Some(ref mut wic) = self.wic {
            wic.skip_one_frame();
            return Ok(());
        }
        let Some(ref reader) = self.reader else {
            return Ok(());
        };
        let mut flags = 0u32;
        let mut timestamp = 0i64;
        let mut sample: Option<IMFSample> = None;
        unsafe {
            reader.ReadSample(
                self.stream_index,
                0,
                None,
                Some(&mut flags),
                Some(&mut timestamp),
                Some(&mut sample),
            )?;
        }
        if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
            self.eof_reached = true;
            let _ = self.seek_to_start();
        }
        Ok(())
    }

    pub fn seek_to_start(&mut self) -> Result<()> {
        if let Some(ref mut wic) = self.wic {
            wic.seek_to_start();
            return Ok(());
        }
        let Some(ref reader) = self.reader else {
            return Ok(());
        };
        let zero = PROPVARIANT::from(0i64);
        unsafe {
            reader.SetCurrentPosition(&GUID::zeroed(), &zero)?;
        }
        Ok(())
    }

    fn reopen_mf_reader(&mut self, gpu: &GpuContext) -> Result<()> {
        let gpu_opt = if self.tier_hw { Some(gpu) } else { None };
        let path = self.source_path.clone();
        self.reader = None;
        if let Some(fresh) = Self::open_tier(&path, gpu_opt, self.tier_adv_vp, self.tier_allow_vp)?
        {
            self.reader = fresh.reader;
            self.stream_index = fresh.stream_index;
            self.output_fmt = fresh.output_fmt;
            return Ok(());
        }
        Err(windows::core::Error::from_win32())
    }

    fn upload_software_frame(
        &mut self,
        gpu: &GpuContext,
        buffer: &windows::Win32::Media::MediaFoundation::IMFMediaBuffer,
    ) -> Result<Option<ID3D11Texture2D>> {
        let w = (self.width & !1).max(2);
        let h = (self.height & !1).max(2);
        let fmt = self.output_fmt.dxgi_format();

        if self.sw_upload_tex.is_none()
            || self.sw_upload_fmt != fmt
            || self.sw_upload_w != w
            || self.sw_upload_h != h
        {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: fmt,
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
            self.sw_upload_fmt = fmt;
            self.sw_upload_w = w;
            self.sw_upload_h = h;
        }

        let Some(ref tex) = self.sw_upload_tex else {
            return Ok(None);
        };

        unsafe {
            match self.output_fmt {
                OutputPixelFormat::Bgra => {
                    let row_bytes = (w * 4) as usize;
                    let total_bytes = row_bytes * h as usize;
                    if let Ok(buf2d) = buffer.cast::<IMF2DBuffer>() {
                        let mut scanline0 = std::ptr::null_mut();
                        let mut pitch = 0i32;
                        if buf2d.Lock2D(&mut scanline0, &mut pitch).is_ok() {
                            if !scanline0.is_null() && pitch != 0 {
                                // Pack top-down BGRA with opaque alpha (handles bottom-up negative pitch MOV/MJPEG).
                                self.sw_pack_buf.resize(total_bytes, 255);
                                for y in 0..h as isize {
                                    let src = scanline0.offset(y * pitch as isize);
                                    let dst = &mut self.sw_pack_buf
                                        [y as usize * row_bytes..(y as usize + 1) * row_bytes];
                                    std::ptr::copy_nonoverlapping(src, dst.as_mut_ptr(), row_bytes);
                                    for px in dst.chunks_exact_mut(4) {
                                        px[3] = 255;
                                    }
                                }
                                gpu.context.UpdateSubresource(
                                    tex,
                                    0,
                                    None,
                                    self.sw_pack_buf.as_ptr() as *const _,
                                    row_bytes as u32,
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
                        if cur_len as usize >= total_bytes && !ptr.is_null() {
                            self.sw_pack_buf.resize(total_bytes, 255);
                            std::ptr::copy_nonoverlapping(ptr, self.sw_pack_buf.as_mut_ptr(), total_bytes);
                            for px in self.sw_pack_buf.chunks_exact_mut(4) {
                                px[3] = 255;
                            }
                            gpu.context.UpdateSubresource(
                                tex,
                                0,
                                None,
                                self.sw_pack_buf.as_ptr() as *const _,
                                row_bytes as u32,
                                0,
                            );
                        }
                        let _ = buffer.Unlock();
                        return Ok(Some(tex.clone()));
                    }
                }
                OutputPixelFormat::Nv12 | OutputPixelFormat::P010 => {
                    let bpp = if self.output_fmt == OutputPixelFormat::P010 { 2u32 } else { 1u32 };
                    let expected_row = w * bpp;
                    let expected_len = expected_row * h * 3 / 2;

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
                        if cur_len >= expected_len && !ptr.is_null() {
                            gpu.context.UpdateSubresource(
                                tex,
                                0,
                                None,
                                ptr as *const _,
                                expected_row,
                                0,
                            );
                        }
                        let _ = buffer.Unlock();
                        return Ok(Some(tex.clone()));
                    }
                }
            }
        }

        Ok(None)
    }
}

unsafe fn detect_color_space(mt: &IMFMediaType) -> VideoColorSpace {
    let tf = mt.GetUINT32(&MF_MT_TRANSFER_FUNCTION).unwrap_or(0);
    let matrix = mt.GetUINT32(&MF_MT_YUV_MATRIX).unwrap_or(0);
    let range = mt.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).unwrap_or(0);
    let full_range = range == MFNominalRange_0_255.0 as u32;

    if tf == MFVideoTransFunc_2084.0 as u32 || tf == MFVideoTransFunc_HLG.0 as u32 {
        return VideoColorSpace::Bt2020Hdr10;
    }
    if matrix == MFVideoTransferMatrix_BT2020_10.0 as u32
        || matrix == MFVideoTransferMatrix_BT2020_12.0 as u32
    {
        return VideoColorSpace::Bt2020Sdr;
    }
    if matrix == MFVideoTransferMatrix_BT601.0 as u32 {
        return if full_range {
            VideoColorSpace::Bt601Full
        } else {
            VideoColorSpace::Bt601Studio
        };
    }

    if full_range {
        VideoColorSpace::Bt709Full
    } else {
        VideoColorSpace::Bt709Studio
    }
}

struct MediaMetrics {
    offset_x: u32,
    offset_y: u32,
    width: u32,
    height: u32,
    par_num: u32,
    par_den: u32,
    fps: f32,
    fps_suspect: bool,
    color_space: VideoColorSpace,
}

/// Selects the primary dynamic video stream, skipping embedded static cover-art tracks
/// (JPEG/MJPG/PNG attachments commonly placed at stream 0 in MKV/MOV/MP4) when a real video stream exists.
unsafe fn select_best_video_stream(reader: &IMFSourceReader) -> u32 {
    let mut first_video: Option<u32> = None;
    for idx in 0..16u32 {
        let Ok(mt) = reader.GetNativeMediaType(idx, 0) else {
            continue;
        };
        let Ok(major) = mt.GetGUID(&MF_MT_MAJOR_TYPE) else {
            continue;
        };
        if major != MFMediaType_Video {
            continue;
        }
        if first_video.is_none() {
            first_video = Some(idx);
        }
        let subtype = mt.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
        let has_fps = mt
            .GetUINT64(&MF_MT_FRAME_RATE)
            .map(|p| (p >> 32) > 0 && (p & 0xFFFF_FFFF) > 0)
            .unwrap_or(false);
        // If this stream is not a still-picture JPEG attachment (or has a real frame rate), pick it!
        if subtype != MFVideoFormat_MJPG || has_fps {
            return idx;
        }
    }
    first_video.unwrap_or(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32)
}

/// Fast lightweight probe (no D3D11 GPU context required) verifying whether Windows Media Foundation
/// or native WIC can directly decode `path` on this machine.
pub fn can_decode_natively(path: &str) -> bool {
    let p = Path::new(path);
    if !p.is_file() {
        return false;
    }
    if probe::is_wic_animation_file(p) {
        return super::gif_decoder::can_decode_wic_anim(path);
    }
    unsafe {
        let mf_ok = MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok();
        let ok = (|| -> Option<()> {
            let url = HSTRING::from(path);
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 2).ok()?;
            let attrs = attrs.unwrap();
            let _ = attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1);
            let reader = MFCreateSourceReaderFromURL(&url, &attrs).ok()?;
            let stream = select_best_video_stream(&reader);
            let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
            reader.SetStreamSelection(stream, true).ok()?;

            for subtype in [MFVideoFormat_NV12, MFVideoFormat_P010, MFVideoFormat_RGB32] {
                let mt: IMFMediaType = MFCreateMediaType().ok()?;
                mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok()?;
                mt.SetGUID(&MF_MT_SUBTYPE, &subtype).ok()?;
                if reader.SetCurrentMediaType(stream, None, &mt).is_ok() {
                    return Some(());
                }
            }
            None
        })()
        .is_some();
        if mf_ok {
            let _ = MFShutdown();
        }
        ok
    }
}

fn read_media_metrics(
    reader: &IMFSourceReader,
    stream_index: u32,
    fallback_cs: VideoColorSpace,
) -> MediaMetrics {
    unsafe {
        let Ok(mt) = reader.GetCurrentMediaType(stream_index) else {
            return MediaMetrics {
                offset_x: 0,
                offset_y: 0,
                width: 1920,
                height: 1080,
                par_num: 1,
                par_den: 1,
                fps: 30.0,
                fps_suspect: true,
                color_space: fallback_cs,
            };
        };

        let mut offset_x = 0u32;
        let mut offset_y = 0u32;
        let mut width = 1920u32;
        let mut height = 1080u32;
        if let Ok(packed) = mt.GetUINT64(&MF_MT_FRAME_SIZE) {
            width = (packed >> 32) as u32;
            height = (packed & 0xFFFF_FFFF) as u32;
        }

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
                offset_x = area.OffsetX.value.max(0) as u32;
                offset_y = area.OffsetY.value.max(0) as u32;
                width = area.Area.cx as u32;
                height = area.Area.cy as u32;
            }
        }

        let mut par_num = 1u32;
        let mut par_den = 1u32;
        if let Ok(packed_par) = mt.GetUINT64(&MF_MT_PIXEL_ASPECT_RATIO) {
            let n = (packed_par >> 32) as u32;
            let d = (packed_par & 0xFFFF_FFFF) as u32;
            if n > 0 && d > 0 {
                par_num = n;
                par_den = d;
            }
        }

        let mut fps = 30.0f32;
        let mut fps_suspect = true;
        if let Ok(packed_fps) = mt.GetUINT64(&MF_MT_FRAME_RATE) {
            let num = (packed_fps >> 32) as u32;
            let den = (packed_fps & 0xFFFF_FFFF) as u32;
            if num > 0 && den > 0 {
                let raw = num as f32 / den as f32;
                if (1.0..=120.5).contains(&raw) {
                    fps = raw;
                    fps_suspect = false;
                } else {
                    // QuickTime `.mov` sometimes stores container timescale (600/1 or 1000/1).
                    // Start safely at 30fps and refine from actual first-sample duration!
                    fps = 30.0;
                    fps_suspect = true;
                }
            }
        }

        let cs = if mt.GetUINT32(&MF_MT_YUV_MATRIX).is_ok()
            || mt.GetUINT32(&MF_MT_TRANSFER_FUNCTION).is_ok()
        {
            detect_color_space(&mt)
        } else {
            fallback_cs
        };

        MediaMetrics {
            offset_x,
            offset_y,
            width: width.max(2),
            height: height.max(2),
            par_num,
            par_den,
            fps,
            fps_suspect,
            color_space: cs,
        }
    }
}
