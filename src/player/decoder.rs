use windows::core::{GUID, HSTRING, Interface, Result, PROPVARIANT};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, D3D11_BIND_DECODER, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_TYPE, DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601,
    DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020,
    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P2020, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709, DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC,
};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFAttributes, IMFDXGIBuffer, IMFMediaType, IMFSample, IMFSourceReader,
    MFCreateAttributes, MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Video,
    MFNominalRange_0_255, MFVideoArea, MFVideoFormat_NV12, MFVideoFormat_P010,
    MFVideoTransFunc_2084, MFVideoTransferMatrix_BT2020_10, MFVideoTransferMatrix_BT2020_12,
    MFVideoTransferMatrix_BT601, MF_LOW_LATENCY, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX, MF_PD_DURATION,
    MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_D3D_MANAGER,
    MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_SOURCE_READER_MEDIASOURCE,
};

use super::gpu::GpuContext;

/// `MF_E_TOPO_CODEC_NOT_FOUND` (e.g. missing Microsoft Store HEVC / AV1 extension on a clean PC).
pub const MF_E_TOPO_CODEC_NOT_FOUND_HR: i32 = -1072868846; // 0xC00D5212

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

    pub fn is_bt2020(self) -> bool {
        matches!(self, Self::Bt2020Sdr | Self::Bt2020Hdr10)
    }
}

pub struct DecodedFrame {
    /// Kept alive ONLY until the frame is staged/presented so D3D11VA recycles DPB slices immediately.
    pub _sample: IMFSample,
    pub texture: ID3D11Texture2D,
    pub subresource_index: u32,
    pub display_offset_x: u32,
    pub display_offset_y: u32,
    pub display_width: u32,
    pub display_height: u32,
    pub par_num: u32,
    pub par_den: u32,
    pub color_space: VideoColorSpace,
    pub timestamp_hns: i64,
    pub is_hw_decode: bool,
    pub _format_changed: bool,
}

/// Zero-dependency Media Foundation video-only decoder with low-latency minimal DPB footprint
/// and automatic hardware-to-software MFT fallback for exotic profiles (Hi10P, over-spec 5K/8K, legacy GPUs).
pub struct VideoDecoder {
    path: String,
    reader: IMFSourceReader,
    using_hw_manager: bool,
    pub coded_width: u32,
    pub coded_height: u32,
    pub offset_x: u32,
    pub offset_y: u32,
    pub width: u32,
    pub height: u32,
    pub par_num: u32,
    pub par_den: u32,
    pub native_fps: f32,
    pub color_space: VideoColorSpace,
    pub last_hw_decode: bool,
    eof_reached: bool,
    sw_upload_tex: Option<ID3D11Texture2D>,
    sw_upload_w: u32,
    sw_upload_h: u32,
    sw_contig_buf: Vec<u8>,
}

impl VideoDecoder {
    pub fn open(path: &str, gpu: &GpuContext) -> Result<Self> {
        // 1. Primary path: Low-latency D3D11VA zero-copy hardware decode
        if gpu.has_video_support {
            if let Ok((reader, m)) = unsafe { open_source_reader(path, Some(gpu)) } {
                return Ok(Self {
                    path: path.to_string(),
                    reader,
                    using_hw_manager: true,
                    coded_width: m.coded_width,
                    coded_height: m.coded_height,
                    offset_x: m.offset_x,
                    offset_y: m.offset_y,
                    width: m.width,
                    height: m.height,
                    par_num: m.par_num,
                    par_den: m.par_den,
                    native_fps: m.fps,
                    color_space: m.color_space,
                    last_hw_decode: true,
                    eof_reached: false,
                    sw_upload_tex: None,
                    sw_upload_w: 0,
                    sw_upload_h: 0,
                    sw_contig_buf: Vec::new(),
                });
            }
        }

        // 2. Universal fallback: Software MFT decode (handles H.264 Hi10P, unsupported GPU profiles, WARP)
        let (reader, m) = unsafe { open_source_reader(path, None)? };
        Ok(Self {
            path: path.to_string(),
            reader,
            using_hw_manager: false,
            coded_width: m.coded_width,
            coded_height: m.coded_height,
            offset_x: m.offset_x,
            offset_y: m.offset_y,
            width: m.width,
            height: m.height,
            par_num: m.par_num,
            par_den: m.par_den,
            native_fps: m.fps,
            color_space: m.color_space,
            last_hw_decode: false,
            eof_reached: false,
            sw_upload_tex: None,
            sw_upload_w: 0,
            sw_upload_h: 0,
            sw_contig_buf: Vec::new(),
        })
    }

    /// Seamlessly hot-swaps to the universal software MFT reader if a GPU driver accepted
    /// `SetCurrentMediaType` during `open()` but rejected the bitstream on the first `ReadSample()`.
    fn fallback_to_software(&mut self) -> Result<()> {
        let (reader, m) = unsafe { open_source_reader(&self.path, None)? };
        self.reader = reader;
        self.using_hw_manager = false;
        self.coded_width = m.coded_width;
        self.coded_height = m.coded_height;
        self.offset_x = m.offset_x;
        self.offset_y = m.offset_y;
        self.width = m.width;
        self.height = m.height;
        self.par_num = m.par_num;
        self.par_den = m.par_den;
        self.native_fps = m.fps;
        self.color_space = m.color_space;
        self.last_hw_decode = false;
        Ok(())
    }

    /// Queries total media duration in 100-nanosecond ticks (`MF_PD_DURATION`), if available.
    pub fn duration_hns(&self) -> Option<i64> {
        unsafe {
            let val = self
                .reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                .ok()?;
            let raw = &(*val.as_raw()).Anonymous.Anonymous;
            let hns = match raw.vt {
                20 => raw.Anonymous.hVal,        // VT_I8
                21 => raw.Anonymous.uhVal as i64, // VT_UI8
                _ => 0,
            };
            if hns > 0 { Some(hns) } else { None }
        }
    }

    /// Returns `true` (and resets the flag) if the stream reached end-of-file since the last check.
    pub fn take_eof_reached(&mut self) -> bool {
        std::mem::take(&mut self.eof_reached)
    }

    /// Reads the next video frame; seamlessly loops back to timestamp 0 at EOF (no pre-buffering).
    pub fn read_next_frame(&mut self, gpu: &GpuContext) -> Result<Option<DecodedFrame>> {
        self.read_next_frame_inner(gpu, true)
    }

    /// Reads the next video frame and stops cleanly with `Ok(None)` at EOF (used by offline transcoder).
    pub fn read_next_frame_no_loop(&mut self, gpu: &GpuContext) -> Result<Option<DecodedFrame>> {
        self.read_next_frame_inner(gpu, false)
    }

    fn read_next_frame_inner(
        &mut self,
        gpu: &GpuContext,
        loop_on_eof: bool,
    ) -> Result<Option<DecodedFrame>> {
        let mut looped_once = false;
        let mut format_changed = false;
        let mut empty_reads = 0u32;
        let mut sw_retried = false;

        loop {
            let mut flags = 0u32;
            let mut timestamp = 0i64;
            let mut sample: Option<IMFSample> = None;

            let read_res = unsafe {
                self.reader.ReadSample(
                    MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut timestamp),
                    Some(&mut sample),
                )
            };

            if let Err(e) = read_res {
                // If hardware MFT rejected an out-of-spec bitstream (and the GPU device itself is healthy),
                // transparently switch to software MFT decode so playback works across all machines!
                if self.using_hw_manager && !sw_retried && !gpu.is_device_lost() {
                    if self.fallback_to_software().is_ok() {
                        sw_retried = true;
                        format_changed = true;
                        continue;
                    }
                }
                return Err(e);
            }

            if (flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0 {
                let m = read_media_metrics(&self.reader, self.color_space);
                self.coded_width = m.coded_width;
                self.coded_height = m.coded_height;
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

            if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                self.eof_reached = true;
                if !loop_on_eof || looped_once {
                    return Ok(None);
                }
                looped_once = true;
                self.seek_to_start()?;
                continue;
            }

            let Some(sample) = sample else {
                empty_reads += 1;
                if empty_reads >= 64 {
                    return Ok(None);
                }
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
                    let mut desc = D3D11_TEXTURE2D_DESC::default();
                    unsafe {
                        texture.GetDesc(&mut desc);
                    }
                    // True D3D11VA hardware decoding writes into a `D3D11_BIND_DECODER` surface.
                    // When an over-spec bitstream (e.g. >4096px wide H.264) silently falls back
                    // inside MFT to CPU software decode and uploads into a plain DXGI surface,
                    // `D3D11_BIND_DECODER` is absent — report `is_hw_decode = false` accurately.
                    let true_hw = (desc.BindFlags & D3D11_BIND_DECODER.0 as u32) != 0;
                    self.last_hw_decode = true_hw;

                    return Ok(Some(DecodedFrame {
                        _sample: sample,
                        texture,
                        subresource_index,
                        display_offset_x: self.offset_x,
                        display_offset_y: self.offset_y,
                        display_width: self.width,
                        display_height: self.height,
                        par_num: self.par_num,
                        par_den: self.par_den,
                        color_space: self.color_space,
                        timestamp_hns: timestamp,
                        is_hw_decode: true_hw,
                        _format_changed: format_changed,
                    }));
                }
            }

            // Fallback path: software decoded frame uploaded via `MAP_WRITE_DISCARD` dynamic NV12 texture
            // using exact `coded_width x coded_height` plane layout (fixes 1080p->1088 UV green bar bugs!).
            self.last_hw_decode = false;
            if let Some(tex) = self.upload_software_nv12(gpu, &buffer)? {
                return Ok(Some(DecodedFrame {
                    _sample: sample,
                    texture: tex,
                    subresource_index: 0,
                    display_offset_x: self.offset_x,
                    display_offset_y: self.offset_y,
                    display_width: self.width,
                    display_height: self.height,
                    par_num: self.par_num,
                    par_den: self.par_den,
                    color_space: self.color_space,
                    timestamp_hns: timestamp,
                    is_hw_decode: false,
                    _format_changed: format_changed,
                }));
            }
        }
    }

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
            self.eof_reached = true;
            self.seek_to_start()?;
        }
        Ok(())
    }

    pub fn seek_to_start(&mut self) -> Result<()> {
        self.seek_to_pts(0)
    }

    pub fn seek_to_pts(&mut self, pts_hns: i64) -> Result<()> {
        let pos = PROPVARIANT::from(pts_hns.max(0));
        unsafe {
            self.reader.SetCurrentPosition(&GUID::zeroed(), &pos)?;
        }
        Ok(())
    }

    /// Seeks to `target_pts_hns` and fast-forwards past preceding IDR/B-frame preroll frames so
    /// resuming from a pause freeze lands strictly forward at `>= target_pts_hns` without any
    /// backward keyframe jump or B-frame twitch, bounded by frame count and wall-clock budget.
    pub fn seek_and_preroll_forward(
        &mut self,
        gpu: &GpuContext,
        target_pts_hns: i64,
    ) -> Result<Option<DecodedFrame>> {
        self.seek_to_pts(target_pts_hns)?;
        let frame_dur_hns = (10_000_000.0 / self.native_fps.clamp(1.0, 240.0)).round() as i64;
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(220);
        const MAX_PREROLL_FRAMES: u32 = 120;

        let mut last_valid: Option<DecodedFrame> = None;
        for step in 0..MAX_PREROLL_FRAMES {
            match self.read_next_frame_no_loop(gpu)? {
                Some(frame) => {
                    let reached = !should_drop_preroll_frame(
                        frame.timestamp_hns,
                        target_pts_hns,
                        frame_dur_hns,
                    );
                    if reached || step + 1 >= MAX_PREROLL_FRAMES || std::time::Instant::now() >= deadline {
                        return Ok(Some(frame));
                    }
                    last_valid = Some(frame);
                }
                None => {
                    // Target was near EOF: wrap cleanly back to frame 0.
                    let _ = self.seek_to_start();
                    return Ok(last_valid);
                }
            }
        }
        Ok(last_valid)
    }

    fn upload_software_nv12(
        &mut self,
        gpu: &GpuContext,
        buffer: &windows::Win32::Media::MediaFoundation::IMFMediaBuffer,
    ) -> Result<Option<ID3D11Texture2D>> {
        let cw = (self.coded_width.max(self.offset_x + self.width) & !1).max(2);
        let ch = (self.coded_height.max(self.offset_y + self.height) & !1).max(2);

        if self.sw_upload_tex.is_none() || self.sw_upload_w != cw || self.sw_upload_h != ch {
            // Must be `D3D11_USAGE_DEFAULT` so the texture works universally across Path B
            // (`CopySubresourceRegion`), Path C (`CreateVideoProcessorInputView`), and Path D (`SRV`).
            let desc = D3D11_TEXTURE2D_DESC {
                Width: cw,
                Height: ch,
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
            self.sw_upload_w = cw;
            self.sw_upload_h = ch;
        }

        let Some(ref tex) = self.sw_upload_tex else {
            return Ok(None);
        };

        unsafe {
            let expected = (cw as usize) * (ch as usize) * 3 / 2;
            if let Ok(buf2d) = buffer.cast::<IMF2DBuffer>() {
                let mut scanline0 = std::ptr::null_mut();
                let mut pitch = 0i32;
                if buf2d.Lock2D(&mut scanline0, &mut pitch).is_ok() {
                    if pitch > 0 && (pitch as u32) >= cw && !scanline0.is_null() {
                        gpu.context.UpdateSubresource(
                            tex,
                            0,
                            None,
                            scanline0 as *const _,
                            pitch as u32,
                            0,
                        );
                        let _ = buf2d.Unlock2D();
                        return Ok(Some(tex.clone()));
                    }
                    let _ = buf2d.Unlock2D();
                }

                if let Ok(len) = buf2d.GetContiguousLength() {
                    let len_usize = len as usize;
                    if len_usize >= expected {
                        self.sw_contig_buf.resize(len_usize, 0);
                        if buf2d.ContiguousCopyTo(&mut self.sw_contig_buf).is_ok() {
                            gpu.context.UpdateSubresource(
                                tex,
                                0,
                                None,
                                self.sw_contig_buf.as_ptr() as *const _,
                                cw,
                                0,
                            );
                            return Ok(Some(tex.clone()));
                        }
                    }
                }
            }

            let mut ptr = std::ptr::null_mut();
            let mut cur_len = 0u32;
            if buffer.Lock(&mut ptr, None, Some(&mut cur_len)).is_ok() {
                if (cur_len as usize) >= expected && !ptr.is_null() {
                    gpu.context
                        .UpdateSubresource(tex, 0, None, ptr as *const _, cw, 0);
                    let _ = buffer.Unlock();
                    return Ok(Some(tex.clone()));
                }
                let _ = buffer.Unlock();
            }
        }

        Ok(None)
    }
}

/// Formats Media Foundation errors with actionable hints when another PC lacks optional codecs.
pub fn format_decode_error(err: &windows::core::Error) -> String {
    if err.code().0 == MF_E_TOPO_CODEC_NOT_FOUND_HR {
        format!(
            "Missing Windows video codec extension (HEVC/AV1) [0x{:08X}]",
            err.code().0 as u32
        )
    } else {
        err.to_string()
    }
}

unsafe fn open_source_reader(
    path: &str,
    hw_gpu: Option<&GpuContext>,
) -> Result<(IMFSourceReader, MediaMetrics)> {
    let mut attrs: Option<IMFAttributes> = None;
    MFCreateAttributes(&mut attrs, 5)?;
    let attrs = attrs.unwrap();
    // Low-latency MFT mode (`CODECAPI_AVLowLatencyMode`): eliminates 4-8 extra pre-buffered 4K
    // output texture slices & batching queues at identical bitrates (saves 50-150 MB 4K VRAM!).
    let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);

    if let Some(gpu) = hw_gpu {
        attrs.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &gpu.dxgi_manager)?;
        attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
    } else {
        // Software fallback only: allow MF format conversion so exotic YUV420P/YUY2/10-bit software
        // decoders always deliver clean NV12 without allocating extra GPU MFT pools on the HW path.
        let _ = attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1);
    }

    let url = HSTRING::from(path);
    let reader = MFCreateSourceReaderFromURL(&url, &attrs)?;

    // Physical audio stream exclusion: zero audio decoder, zero WASAPI session.
    reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
    reader.SetStreamSelection(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, true)?;

    let native_cs = reader
        .GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0)
        .ok()
        .map(|mt| detect_color_space(&mt))
        .unwrap_or(VideoColorSpace::Bt709Studio);

    // Negotiate P010 for 10-bit HDR10 hardware decode; negotiate NV12 first for SDR & software decode
    // (halving per-frame memory from 24 bpp P010 down to 12 bpp NV12 whenever supported!).
    let mut negotiated_p010 = false;
    if hw_gpu.is_some() && native_cs.is_hdr() {
        if let Ok(p010_type) = MFCreateMediaType() {
            let _ = p010_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video);
            let _ = p010_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_P010);
            if reader
                .SetCurrentMediaType(
                    MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                    None,
                    &p010_type,
                )
                .is_ok()
            {
                negotiated_p010 = true;
            }
        }
    }

    if !negotiated_p010 {
        let out_type: IMFMediaType = MFCreateMediaType()?;
        out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        if reader
            .SetCurrentMediaType(
                MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                None,
                &out_type,
            )
            .is_err()
        {
            let p010_type: IMFMediaType = MFCreateMediaType()?;
            p010_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            p010_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_P010)?;
            reader.SetCurrentMediaType(
                MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                None,
                &p010_type,
            )?;
        }
    }

    let m = read_media_metrics(&reader, native_cs);
    Ok((reader, m))
}

unsafe fn detect_color_space(mt: &IMFMediaType) -> VideoColorSpace {
    let tf = mt.GetUINT32(&MF_MT_TRANSFER_FUNCTION).unwrap_or(0);
    let matrix = mt.GetUINT32(&MF_MT_YUV_MATRIX).unwrap_or(0);
    let range = mt.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).unwrap_or(0);
    let full_range = range == MFNominalRange_0_255.0 as u32;

    if tf == MFVideoTransFunc_2084.0 as u32 {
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
    coded_width: u32,
    coded_height: u32,
    offset_x: u32,
    offset_y: u32,
    width: u32,
    height: u32,
    par_num: u32,
    par_den: u32,
    fps: f32,
    color_space: VideoColorSpace,
}

fn read_media_metrics(
    reader: &IMFSourceReader,
    fallback_cs: VideoColorSpace,
) -> MediaMetrics {
    unsafe {
        let Ok(mt) = reader.GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32) else {
            return MediaMetrics {
                coded_width: 1920,
                coded_height: 1080,
                offset_x: 0,
                offset_y: 0,
                width: 1920,
                height: 1080,
                par_num: 1,
                par_den: 1,
                fps: 30.0,
                color_space: fallback_cs,
            };
        };

        let mut coded_width = 1920u32;
        let mut coded_height = 1080u32;
        if let Ok(packed) = mt.GetUINT64(&MF_MT_FRAME_SIZE) {
            coded_width = ((packed >> 32) as u32).max(2);
            coded_height = ((packed & 0xFFFF_FFFF) as u32).max(2);
        }

        let mut offset_x = 0u32;
        let mut offset_y = 0u32;
        let mut width = coded_width;
        let mut height = coded_height;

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
        if let Ok(packed_fps) = mt.GetUINT64(&MF_MT_FRAME_RATE) {
            let num = (packed_fps >> 32) as u32;
            let den = (packed_fps & 0xFFFF_FFFF) as u32;
            if num > 0 && den > 0 {
                fps = (num as f32 / den as f32).clamp(1.0, 240.0);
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
            coded_width,
            coded_height,
            offset_x,
            offset_y,
            width: width.max(2),
            height: height.max(2),
            par_num,
            par_den,
            fps,
            color_space: cs,
        }
    }
}

/// Returns `true` when a frame decoded immediately after `SetCurrentPosition(target_pts_hns)`
/// belongs to the preceding IDR/GOP preroll and should be dropped to avoid a backward jump.
pub(crate) fn should_drop_preroll_frame(
    sample_pts_hns: i64,
    target_pts_hns: i64,
    frame_dur_hns: i64,
) -> bool {
    if target_pts_hns <= 0 {
        return false;
    }
    let tolerance = (frame_dur_hns.max(1)) / 2;
    sample_pts_hns < target_pts_hns.saturating_sub(tolerance)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preroll_drops_earlier_gop_frames_and_accepts_forward_target_within_half_frame() {
        let frame_30fps = 333_333; // ~33.3 ms in 100ns units
        let target = 5_000_000; // 0.500 s

        // Preceding IDR keyframe at 0.000s and intermediate frame at 0.400s -> dropped
        assert!(should_drop_preroll_frame(0, target, frame_30fps));
        assert!(should_drop_preroll_frame(4_000_000, target, frame_30fps));
        assert!(should_drop_preroll_frame(4_666_666, target, frame_30fps));

        // Within half-frame tolerance (0.484s) or strictly forward (>= 0.500s) -> accepted
        assert!(!should_drop_preroll_frame(4_840_000, target, frame_30fps));
        assert!(!should_drop_preroll_frame(5_000_000, target, frame_30fps));
        assert!(!should_drop_preroll_frame(5_333_333, target, frame_30fps));

        // Seeking to 0 never drops frames
        assert!(!should_drop_preroll_frame(0, 0, frame_30fps));
    }
}
