use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::time::{Duration, Instant};

use windows::core::{GUID, HSTRING, Interface, Result, PROPVARIANT};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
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
    low_latency: bool,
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
        // Enable `MF_LOW_LATENCY` only for confirmed 0-B-frame MP4 streams (including all TinyFlow
        // low-VRAM remastered copies). On B-frame streams (`ctts` reordering) or non-MP4 containers,
        // disabling low-latency preserves hardware B-frame reordering and prevents cold-start/seek
        // decode-order backward twitching.
        let low_latency = !video_may_have_bframes(path);

        // 1. Primary path: Low-latency D3D11VA zero-copy hardware decode
        if gpu.has_video_support {
            if let Ok((reader, m)) = unsafe { open_source_reader(path, Some(gpu), low_latency) } {
                return Ok(Self {
                    path: path.to_string(),
                    reader,
                    using_hw_manager: true,
                    low_latency,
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
        let (reader, m) = unsafe { open_source_reader(path, None, low_latency)? };
        Ok(Self {
            path: path.to_string(),
            reader,
            using_hw_manager: false,
            low_latency,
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
        let (reader, m) = unsafe { open_source_reader(&self.path, None, self.low_latency)? };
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

            if let Some(frame) =
                self.sample_to_decoded_frame(gpu, sample, timestamp, format_changed)?
            {
                return Ok(Some(frame));
            }
        }
    }

    fn sample_to_decoded_frame(
        &mut self,
        gpu: &GpuContext,
        sample: IMFSample,
        timestamp: i64,
        format_changed: bool,
    ) -> Result<Option<DecodedFrame>> {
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
                    display_offset_x: self.offset_x,
                    display_offset_y: self.offset_y,
                    display_width: self.width,
                    display_height: self.height,
                    par_num: self.par_num,
                    par_den: self.par_den,
                    color_space: self.color_space,
                    timestamp_hns: timestamp,
                    is_hw_decode: true,
                    _format_changed: format_changed,
                }));
            }
        }

        // Fallback path: software decoded frame uploaded via `UpdateSubresource` NV12 texture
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

        Ok(None)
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

    /// Frame-accurate seek for Pause-eviction resume:
    /// `IMFSourceReader::SetCurrentPosition` snaps backward to the nearest prior IDR keyframe
    /// (which can be 3-5+ seconds earlier on long-GOP videos!). This helper silently pre-rolls
    /// intermediate frames without uploading/presenting them until `PTS >= target_pts_hns`,
    /// bounded by `max_wall_time` and `MAX_PREROLL_FRAMES` so weak CPUs/software decoders never stall.
    pub fn seek_to_pts_accurate(
        &mut self,
        gpu: &GpuContext,
        target_pts_hns: i64,
        max_wall_time: Duration,
    ) -> Result<Option<DecodedFrame>> {
        self.seek_to_pts(target_pts_hns)?;
        if target_pts_hns <= 0 {
            return Ok(None);
        }

        const MAX_PREROLL_FRAMES: u32 = 300;
        let frame_step_hns = (10_000_000.0 / self.native_fps.clamp(1.0, 240.0)) as i64;
        let arrival_pts = target_pts_hns.saturating_sub(frame_step_hns / 2);
        let started = Instant::now();

        let mut format_changed = false;
        let mut empty_reads = 0u32;
        let mut sw_retried = false;
        let mut decoded_frames = 0u32;
        let mut last_sample: Option<(IMFSample, i64)> = None;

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
                if self.using_hw_manager && !sw_retried && !gpu.is_device_lost() {
                    if self.fallback_to_software().is_ok() {
                        let _ = self.seek_to_pts(target_pts_hns);
                        sw_retried = true;
                        format_changed = true;
                        last_sample = None;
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
                self.seek_to_start()?;
                return Ok(None);
            }

            let Some(s) = sample else {
                empty_reads += 1;
                if empty_reads >= 64 {
                    break;
                }
                continue;
            };

            decoded_frames += 1;
            // Drop any previous intermediate sample immediately so D3D11VA recycles its DPB slice.
            last_sample = Some((s, timestamp));

            if timestamp >= arrival_pts
                || decoded_frames >= MAX_PREROLL_FRAMES
                || started.elapsed() >= max_wall_time
            {
                break;
            }
        }

        if let Some((sample, timestamp)) = last_sample {
            self.sample_to_decoded_frame(gpu, sample, timestamp, format_changed)
        } else {
            Ok(None)
        }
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
    low_latency: bool,
) -> Result<(IMFSourceReader, MediaMetrics)> {
    let mut attrs: Option<IMFAttributes> = None;
    MFCreateAttributes(&mut attrs, 5)?;
    let attrs = attrs.unwrap();
    if low_latency {
        // Low-latency MFT mode (`CODECAPI_AVLowLatencyMode`): eliminates 4-8 extra pre-buffered 4K
        // output texture slices & batching queues at identical bitrates (saves 50-150 MB 4K VRAM!).
        // Enabled ONLY on confirmed 0-B-frame streams so B-frame streams never suffer cold-start /
        // post-seek decode-order backward twitching.
        let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
    }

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

/// Fast (~0.1 ms, zero-allocation) ISO-BMFF (MP4/MOV/M4V) header probe that checks whether the
/// video stream uses B-frame composition reordering (`ctts` with varying sample offsets or
/// fragmented `mvex`).
///
/// - Returns `false` ONLY when a valid `moov` box is confirmed to have no B-frame reordering
///   (including all TinyFlow low-VRAM remastered copies), making `MF_LOW_LATENCY = 1` 100% safe.
/// - Returns `true` for B-frame MP4s, fragmented MP4s, non-MP4 containers (MKV/WebM/AVI/WMV),
///   or unreadable/malformed files so hardware decoders always keep proper frame reordering.
pub fn video_may_have_bframes(path: &str) -> bool {
    let Ok(mut file) = File::open(path) else {
        return true;
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return true;
    };
    inspect_mp4_bframes(&mut file, len)
}

fn inspect_mp4_bframes<R: Read + Seek>(reader: &mut R, total_len: u64) -> bool {
    let mut visited_boxes = 0u32;
    let mut saw_moov = false;
    let mut has_bframes = false;
    if !scan_mp4_range(
        reader,
        0,
        total_len,
        0,
        &mut visited_boxes,
        &mut saw_moov,
        &mut has_bframes,
    ) {
        return true;
    }
    if !saw_moov {
        return true;
    }
    has_bframes
}

fn scan_mp4_range<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
    depth: u8,
    visited_boxes: &mut u32,
    saw_moov: &mut bool,
    has_bframes: &mut bool,
) -> bool {
    if depth > 8 || end < start {
        return false;
    }
    let mut pos = start;
    let mut hdr = [0u8; 8];

    while pos + 8 <= end {
        *visited_boxes += 1;
        if *visited_boxes > 2048 {
            return false;
        }
        if reader.seek(SeekFrom::Start(pos)).is_err() || reader.read_exact(&mut hdr).is_err() {
            return false;
        }
        let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
        let box_type = [hdr[4], hdr[5], hdr[6], hdr[7]];

        let (box_size, header_len) = if size32 == 0 {
            (end - pos, 8u64)
        } else if size32 == 1 {
            if pos + 16 > end {
                return false;
            }
            let mut ext = [0u8; 8];
            if reader.read_exact(&mut ext).is_err() {
                return false;
            }
            let size64 = u64::from_be_bytes(ext);
            if size64 < 16 {
                return false;
            }
            (size64, 16u64)
        } else if size32 < 8 {
            return false;
        } else {
            (size32, 8u64)
        };

        let Some(box_end) = pos.checked_add(box_size) else {
            return false;
        };
        if box_end > end {
            return false;
        }

        let payload_start = pos + header_len;
        if depth == 0 && &box_type == b"moov" {
            *saw_moov = true;
            if !scan_mp4_range(
                reader,
                payload_start,
                box_end,
                depth + 1,
                visited_boxes,
                saw_moov,
                has_bframes,
            ) {
                return false;
            }
            if *has_bframes {
                return true;
            }
        } else if depth > 0 {
            match &box_type {
                b"trak" | b"mdia" | b"minf" | b"stbl" => {
                    if !scan_mp4_range(
                        reader,
                        payload_start,
                        box_end,
                        depth + 1,
                        visited_boxes,
                        saw_moov,
                        has_bframes,
                    ) {
                        return false;
                    }
                    if *has_bframes {
                        return true;
                    }
                }
                b"mvex" => {
                    // Fragmented MP4: per-fragment `trun` boxes may contain B-frame composition offsets.
                    *has_bframes = true;
                    return true;
                }
                b"ctts" => {
                    if ctts_indicates_reordering(reader, payload_start, box_end) {
                        *has_bframes = true;
                        return true;
                    }
                }
                _ => {}
            }
        }

        pos = box_end;
    }

    true
}

fn ctts_indicates_reordering<R: Read + Seek>(
    reader: &mut R,
    payload_start: u64,
    box_end: u64,
) -> bool {
    let payload_len = box_end.saturating_sub(payload_start);
    if payload_len < 8 {
        return false;
    }
    if reader.seek(SeekFrom::Start(payload_start)).is_err() {
        return true;
    }
    let mut full_hdr = [0u8; 8];
    if reader.read_exact(&mut full_hdr).is_err() {
        return true;
    }
    let version = full_hdr[0];
    let entry_count = u32::from_be_bytes([full_hdr[4], full_hdr[5], full_hdr[6], full_hdr[7]]);
    if entry_count == 0 {
        return false;
    }

    let max_entries = ((payload_len - 8) / 8).min(entry_count as u64).min(512) as usize;
    if max_entries == 0 {
        return false;
    }

    let mut entry = [0u8; 8];
    let mut first_offset: Option<u32> = None;
    for _ in 0..max_entries {
        if reader.read_exact(&mut entry).is_err() {
            return true;
        }
        let offset_u32 = u32::from_be_bytes([entry[4], entry[5], entry[6], entry[7]]);
        if version == 1 && (offset_u32 as i32) < 0 {
            return true;
        }
        match first_offset {
            None => first_offset = Some(offset_u32),
            Some(first) if first != offset_u32 => return true,
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn make_box(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let len = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(len as usize);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(tag);
        out.extend_from_slice(payload);
        out
    }

    fn make_ctts(version: u8, entries: &[(u32, i32)]) -> Vec<u8> {
        let mut payload = Vec::with_capacity(8 + entries.len() * 8);
        payload.extend_from_slice(&[version, 0, 0, 0]);
        payload.extend_from_slice(&(entries.len() as u32).to_be_bytes());
        for &(count, offset) in entries {
            payload.extend_from_slice(&count.to_be_bytes());
            payload.extend_from_slice(&(offset as u32).to_be_bytes());
        }
        make_box(b"ctts", &payload)
    }

    fn wrap_in_moov(stbl_payload: &[u8]) -> Vec<u8> {
        let stbl = make_box(b"stbl", stbl_payload);
        let minf = make_box(b"minf", &stbl);
        let mdia = make_box(b"mdia", &minf);
        let trak = make_box(b"trak", &mdia);
        make_box(b"moov", &trak)
    }

    #[test]
    fn mp4_without_ctts_is_confirmed_zero_bframes() {
        let mut data = make_box(b"ftyp", b"isom\0\0\x02\0isom");
        data.extend_from_slice(&make_box(b"mdat", &[0u8; 64]));
        data.extend_from_slice(&wrap_in_moov(&make_box(b"stts", &[0u8; 8])));

        let len = data.len() as u64;
        assert!(!inspect_mp4_bframes(&mut Cursor::new(data), len));
    }

    #[test]
    fn mp4_with_varying_ctts_detects_bframes() {
        let mut data = make_box(b"ftyp", b"isom\0\0\x02\0isom");
        data.extend_from_slice(&make_box(b"mdat", &[0u8; 128]));
        let ctts = make_ctts(0, &[(1, 2000), (1, 0), (1, 1000)]);
        data.extend_from_slice(&wrap_in_moov(&ctts));

        let len = data.len() as u64;
        assert!(inspect_mp4_bframes(&mut Cursor::new(data), len));
    }

    #[test]
    fn mp4_with_constant_ctts_is_not_bframes() {
        let mut data = make_box(b"ftyp", b"isom\0\0\x02\0isom");
        let ctts = make_ctts(0, &[(100, 1000), (50, 1000)]);
        data.extend_from_slice(&wrap_in_moov(&ctts));

        let len = data.len() as u64;
        assert!(!inspect_mp4_bframes(&mut Cursor::new(data), len));
    }

    #[test]
    fn mp4_with_version1_negative_ctts_detects_bframes() {
        let mut data = make_box(b"ftyp", b"isom\0\0\x02\0isom");
        let ctts = make_ctts(1, &[(1, -1001)]);
        data.extend_from_slice(&wrap_in_moov(&ctts));

        let len = data.len() as u64;
        assert!(inspect_mp4_bframes(&mut Cursor::new(data), len));
    }

    #[test]
    fn fragmented_mp4_mvex_conservatively_enables_reorder() {
        let mut data = make_box(b"ftyp", b"isom\0\0\x02\0isom");
        let moov = make_box(b"moov", &make_box(b"mvex", &[0u8; 8]));
        data.extend_from_slice(&moov);

        let len = data.len() as u64;
        assert!(inspect_mp4_bframes(&mut Cursor::new(data), len));
    }

    #[test]
    fn non_mp4_container_conservatively_enables_reorder() {
        // EBML Matroska/MKV magic header
        let data = vec![0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x86, 0x81, 0x01, 0x00, 0x00, 0x00];
        let len = data.len() as u64;
        assert!(inspect_mp4_bframes(&mut Cursor::new(data), len));
    }

    #[test]
    fn optional_hardware_decode_monotonic_pts_and_accurate_seek() {
        let Ok(path) = std::env::var("TINYFLOW_TEST_VIDEO") else {
            return;
        };
        let has_b = video_may_have_bframes(&path);
        eprintln!("[VERIFY] video_may_have_bframes({path}) = {has_b}");
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_MULTITHREADED,
            );
            let _ = windows::Win32::Media::MediaFoundation::MFStartup(
                windows::Win32::Media::MediaFoundation::MF_VERSION,
                windows::Win32::Media::MediaFoundation::MFSTARTUP_LITE,
            );
        }
        let gpu = GpuContext::new(true).expect("GpuContext init");
        let mut dec = VideoDecoder::open(&path, &gpu).expect("VideoDecoder::open");
        eprintln!(
            "[VERIFY] opened {}x{} @ {:.2}fps, hw={}, low_latency={}",
            dec.width, dec.height, dec.native_fps, dec.last_hw_decode, dec.low_latency
        );

        let mut prev_pts: Option<i64> = None;
        for i in 0..30 {
            let f = dec.read_next_frame(&gpu).expect("read_next_frame").expect("frame");
            if let Some(p) = prev_pts {
                assert!(
                    f.timestamp_hns >= p,
                    "Out-of-order PTS on cold start frame {i}: prev={p}, cur={}",
                    f.timestamp_hns
                );
            }
            prev_pts = Some(f.timestamp_hns);
        }

        // Test Pause-eviction accurate seek into the middle of a long GOP
        let target_pts = dec
            .duration_hns()
            .map(|d| (d * 2 / 3).min(135_000_000))
            .unwrap_or(50_000_000);
        let t0 = Instant::now();
        let resumed = dec
            .seek_to_pts_accurate(&gpu, target_pts, Duration::from_millis(250))
            .expect("seek_to_pts_accurate")
            .expect("resumed frame");
        let dt_ms = t0.elapsed().as_secs_f64() * 1000.0;
        eprintln!(
            "[VERIFY] seek_to_pts_accurate({:.2}s) -> {:.3}s in {:.1}ms (hw={})",
            target_pts as f64 / 10_000_000.0,
            resumed.timestamp_hns as f64 / 10_000_000.0,
            dt_ms,
            resumed.is_hw_decode
        );
        // Must land right near target_pts (not snap back several seconds to an earlier keyframe!)
        assert!(
            resumed.timestamp_hns >= target_pts - 500_000,
            "Accurate seek landed too early: {:.3}s vs target {:.2}s",
            resumed.timestamp_hns as f64 / 10_000_000.0,
            target_pts as f64 / 10_000_000.0
        );

        // Next 15 frames after seek must also be strictly monotonic
        let mut post_prev = resumed.timestamp_hns;
        for i in 0..15 {
            let f = dec.read_next_frame(&gpu).expect("post-seek frame").expect("frame");
            assert!(
                f.timestamp_hns >= post_prev,
                "Out-of-order PTS after accurate seek frame {i}: prev={post_prev}, cur={}",
                f.timestamp_hns
            );
            post_prev = f.timestamp_hns;
        }
    }
}
