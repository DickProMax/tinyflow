#[cfg(target_arch = "x86_64")]
mod vpl;

use std::time::{Duration, Instant};

use windows::core::{GUID, HSTRING, Interface, Result, PROPVARIANT};
use windows::Win32::Foundation::{E_FAIL, E_OUTOFMEMORY};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, D3D11_BIND_DECODER, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_TYPE, DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601,
    DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020,
    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P2020, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709, DXGI_FORMAT, DXGI_FORMAT_NV12,
    DXGI_FORMAT_P010, DXGI_SAMPLE_DESC,
};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMF2DBuffer2, IMFAttributes, IMFDXGIBuffer, IMFMediaBuffer, IMFSample,
    IMFMediaType, IMFSourceReader, MF2DBuffer_LockFlags_Read, MFCreateAttributes, MFCreateMediaType,
    MFCreateSourceReaderFromURL, MFMediaType_Video, MFNominalRange_0_255, MFVideoArea,
    MFVideoFormat_NV12, MFVideoFormat_P010,
    MFVideoTransFunc_2084, MFVideoTransferMatrix_BT2020_10, MFVideoTransferMatrix_BT2020_12,
    MFVideoTransferMatrix_BT601, MF_E_BUFFERTOOSMALL, MF_E_INVALIDMEDIATYPE, MF_LOW_LATENCY,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX, MF_PD_DURATION,
    MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_D3D11_BIND_FLAGS,
    MF_SOURCE_READER_D3D_MANAGER,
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
    pub(super) slice_lease: Option<std::sync::Arc<()>>,
    pub texture: ID3D11Texture2D,
    pub texture_desc: D3D11_TEXTURE2D_DESC,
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
}

/// Logical payload of the decoder array, excluding driver allocation padding.
/// A single surface may be one of many separate textures with no visible pool size.
pub(crate) fn decoder_array_bytes(desc: &D3D11_TEXTURE2D_DESC) -> Option<u64> {
    if desc.ArraySize <= 1
        || desc.MipLevels != 1
        || desc.SampleDesc.Count != 1
        || desc.BindFlags & D3D11_BIND_DECODER.0 as u32 == 0
    {
        return None;
    }
    let layout = SoftwareLayout::new(desc.Width, desc.Height, desc.Format).ok()?;
    Some(u64::from(layout.packed_len) * u64::from(desc.ArraySize))
}

/// Keep the exact Media Foundation ratio through decoding and export.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameRate {
    pub numerator: u32,
    pub denominator: u32,
}

impl FrameRate {
    pub fn new(numerator: u32, denominator: u32) -> Self {
        if numerator == 0 || denominator == 0 {
            return Self { numerator: 30, denominator: 1 };
        }
        Self { numerator, denominator }
    }

    pub fn fps(self) -> f64 {
        self.numerator as f64 / self.denominator as f64
    }

    pub fn packed(self) -> u64 {
        (u64::from(self.numerator) << 32) | u64::from(self.denominator)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReaderMode {
    DecodeOnly,
    Hardware,
    Software,
}

/// Zero-dependency Media Foundation video-only decoder with low-latency minimal DPB footprint
/// and automatic hardware-to-software MFT fallback for exotic profiles (Hi10P, over-spec 5K/8K, legacy GPUs).
pub struct VideoDecoder {
    path: String,
    reader: IMFSourceReader,
    #[cfg(target_arch = "x86_64")]
    vpl: Option<vpl::Decoder>,
    mode: ReaderMode,
    resume_pts: i64,
    discard_before: Option<i64>,
    preroll_budget: Duration,
    pub coded_width: u32,
    pub coded_height: u32,
    pub offset_x: u32,
    pub offset_y: u32,
    pub width: u32,
    pub height: u32,
    pub par_num: u32,
    pub par_den: u32,
    pub frame_rate: FrameRate,
    pub color_space: VideoColorSpace,
    pub last_hw_decode: bool,
    eof_reached: bool,
    format: DXGI_FORMAT,
    default_stride: Option<i32>,
    sw_upload: Option<(ID3D11Texture2D, D3D11_TEXTURE2D_DESC)>,
    sw_contig_buf: Vec<u8>,
}

impl VideoDecoder {
    pub fn open_for_playback(path: &str, gpu: &GpuContext) -> Result<Self> {
        Self::open_paced(path, gpu, 0, 100)
    }

    pub(super) fn open_paced(
        path: &str,
        gpu: &GpuContext,
        fps_cap: u32,
        speed_percent: u32,
    ) -> Result<Self> {
        let limit = if fps_cap == 0 {
            f64::INFINITY
        } else {
            f64::from(fps_cap) * 100.0 / f64::from(speed_percent.clamp(25, 200))
        };
        Self::open_with_mode(path, gpu, ReaderMode::DecodeOnly, limit)
    }

    pub fn open(path: &str, gpu: &GpuContext) -> Result<Self> {
        Self::open_with_mode(path, gpu, ReaderMode::Hardware, f64::INFINITY)
    }

    fn open_with_mode(
        path: &str, gpu: &GpuContext, mode: ReaderMode, _fps_limit: f64,
    ) -> Result<Self> {
        let (reader, m, mode) = open_reader_with_fallback(path, gpu, mode)?;
        #[cfg(target_arch = "x86_64")]
        let (reader, vpl) = if mode == ReaderMode::DecodeOnly {
            match vpl::Decoder::open(path, gpu, &reader, &m, _fps_limit) {
                Ok((native, decoder)) => (native, Some(decoder)),
                Err(_) => (reader, None),
            }
        } else {
            (reader, None)
        };
        Ok(Self {
            path: path.to_string(),
            reader,
            #[cfg(target_arch = "x86_64")]
            vpl,
            mode,
            resume_pts: 0,
            discard_before: None,
            preroll_budget: Duration::ZERO,
            coded_width: m.coded_width,
            coded_height: m.coded_height,
            offset_x: m.offset_x,
            offset_y: m.offset_y,
            width: m.width,
            height: m.height,
            par_num: m.par_num,
            par_den: m.par_den,
            frame_rate: m.frame_rate,
            color_space: m.color_space,
            last_hw_decode: mode != ReaderMode::Software,
            eof_reached: false,
            format: m.format,
            default_stride: m.default_stride,
            sw_upload: None,
            sw_contig_buf: Vec::new(),
        })
    }

    pub(crate) fn backend_name(&self) -> &'static str {
        #[cfg(target_arch = "x86_64")]
        if self.vpl.is_some() {
            return "Intel oneVPL (D3D11)";
        }
        "Media Foundation"
    }

    /// Some drivers accept a media type but fail when allocating the first output surface.
    fn retry_reader(&mut self, gpu: &GpuContext) -> Result<()> {
        let next = match self.mode {
            #[cfg(target_arch = "x86_64")]
            ReaderMode::DecodeOnly if self.vpl.is_some() => ReaderMode::DecodeOnly,
            ReaderMode::DecodeOnly => ReaderMode::Hardware,
            ReaderMode::Hardware => ReaderMode::Software,
            ReaderMode::Software => return Err(E_FAIL.into()),
        };
        let (reader, m, mode) = open_reader_with_fallback(&self.path, gpu, next)?;
        #[cfg(target_arch = "x86_64")]
        {
            self.vpl = None;
        }
        self.reader = reader;
        self.mode = mode;
        self.last_hw_decode = mode != ReaderMode::Software;
        self.apply_metrics(m);
        if self.resume_pts > 0 {
            self.seek_to_pts(self.resume_pts)?;
        }
        Ok(())
    }

    fn apply_metrics(&mut self, m: MediaMetrics) {
        self.format = m.format;
        self.default_stride = m.default_stride;
        self.coded_width = m.coded_width;
        self.coded_height = m.coded_height;
        self.offset_x = m.offset_x;
        self.offset_y = m.offset_y;
        self.width = m.width;
        self.height = m.height;
        self.par_num = m.par_num;
        self.par_den = m.par_den;
        self.frame_rate = m.frame_rate;
        self.color_space = m.color_space;
    }

    /// Queries total media duration in 100-nanosecond ticks (`MF_PD_DURATION`), if available.
    pub fn duration_hns(&self) -> Option<i64> {
        unsafe {
            let val = self
                .reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                .ok()?;
            let raw = &val.as_raw().Anonymous.Anonymous;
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
        self.read_matching_frame(gpu, true, |_, _, _| true)
    }

    /// Select by source timestamp before accessing a DXGI surface or uploading
    /// software pixels. The second callback argument marks the start of a loop.
    pub fn read_matching_frame(
        &mut self,
        gpu: &GpuContext,
        loop_on_eof: bool,
        mut keep: impl FnMut(i64, bool, &IMFSample) -> bool,
    ) -> Result<Option<DecodedFrame>> {
        let mut rewound = false;
        let (sample, timestamp) = loop {
            match self.read_sample(gpu)? {
                Some((sample, pts)) if keep(pts, rewound, &sample) => break (sample, pts),
                Some(_) => continue,
                None if loop_on_eof && !rewound => {
                    self.seek_to_start()?;
                    rewound = true;
                }
                None => return Ok(None),
            }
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
                    #[cfg(target_arch = "x86_64")]
                    slice_lease: self.vpl.as_ref()
                        .map(|decoder| decoder.retain(subresource_index))
                        .transpose()?,
                    #[cfg(not(target_arch = "x86_64"))]
                    slice_lease: None,
                    texture,
                    texture_desc: desc,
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
                }));
            }
        }

        // Software MFTs return system memory with the negotiated NV12 or P010 layout.
        self.last_hw_decode = false;
        let (texture, texture_desc) = self.upload_software_frame(gpu, &buffer)?;
        Ok(Some(DecodedFrame {
            _sample: sample,
            slice_lease: None,
            texture,
            texture_desc,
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
        }))
    }

    fn read_output(&mut self) -> Result<(Option<IMFSample>, i64, u32)> {
        #[cfg(target_arch = "x86_64")]
        if let Some(decoder) = &mut self.vpl {
            return Ok(match decoder.read(&self.reader)? {
                Some((sample, pts)) => (Some(sample), pts, 0),
                None => (None, 0, MF_SOURCE_READERF_ENDOFSTREAM.0 as u32),
            });
        }
        let mut flags = 0;
        let mut timestamp = 0;
        let mut sample = None;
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
        Ok((sample, timestamp, flags))
    }

    fn read_sample(&mut self, gpu: &GpuContext) -> Result<Option<(IMFSample, i64)>> {
        let mut empty_reads = 0;
        let mut preroll_frames = 0;
        let mut wait_budget = std::mem::take(&mut self.preroll_budget);
        loop {
            let (sample, timestamp, flags) = match self.read_output() {
                Ok(output) => output,
                Err(e) => {
                    if self.mode != ReaderMode::Software
                        && !gpu.is_device_lost()
                        && self.retry_reader(gpu).is_ok()
                    {
                        continue;
                    }
                    return Err(e);
                }
            };

            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                self.apply_metrics(read_media_metrics(&self.reader, self.color_space)?);
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                self.eof_reached = true;
                return Ok(None);
            }
            let Some(sample) = sample else {
                empty_reads += 1;
                if empty_reads >= 64 {
                    return Err(E_FAIL.into());
                }
                continue;
            };
            if self.discard_before.is_some_and(|limit| timestamp < limit) {
                drop(sample);
                // A CPU-speed burst from the previous keyframe can leave the driver
                // holding extra surfaces. Only low-usage resume gets a wait budget.
                preroll_frames += 1;
                if preroll_frames == 5 && !wait_budget.is_zero() && self.mode != ReaderMode::Software {
                    preroll_frames = 0;
                    let start = Instant::now();
                    let timeout_ms = wait_budget.as_millis().min(24) as u32;
                    wait_budget = if timeout_ms > 0 && gpu.wait_for_preroll(timeout_ms) {
                        wait_budget.saturating_sub(start.elapsed())
                    } else {
                        Duration::ZERO
                    };
                }
                continue;
            }
            self.discard_before = None;
            self.resume_pts = timestamp.saturating_add(1);
            return Ok(Some((sample, timestamp)));
        }
    }

    pub(super) fn resume_after_pause(&mut self, pts_hns: i64, mode: crate::config::PlaybackMode) -> Result<()> {
        self.seek_to_pts(pts_hns)?;
        if mode == crate::config::PlaybackMode::LowUsage {
            // Bound the added delay even when the preceding keyframe is far away.
            self.preroll_budget = Duration::from_millis(128);
        }
        Ok(())
    }

    pub fn seek_to_start(&mut self) -> Result<()> {
        self.seek_to_pts(0)
    }

    pub fn seek_to_pts(&mut self, pts_hns: i64) -> Result<()> {
        let pos = PROPVARIANT::from(pts_hns.max(0));
        let positioned = unsafe { self.reader.SetCurrentPosition(&GUID::zeroed(), &pos) };
        #[cfg(target_arch = "x86_64")]
        let positioned = if let Some(vpl) = &mut self.vpl {
            vpl.reset(positioned.is_ok());
            Ok(())
        } else {
            positioned
        };
        positioned?;
        // A seek can land on a preceding keyframe, including when resuming
        // after decoder eviction or switching to a fallback reader.
        self.resume_pts = pts_hns.max(0);
        self.discard_before = (pts_hns > 0).then_some(pts_hns);
        self.preroll_budget = Duration::ZERO;
        Ok(())
    }

    fn upload_software_frame(
        &mut self,
        gpu: &GpuContext,
        buffer: &IMFMediaBuffer,
    ) -> Result<(ID3D11Texture2D, D3D11_TEXTURE2D_DESC)> {
        // The coded height determines where the UV plane starts, even for a cropped aperture.
        let layout = SoftwareLayout::new(self.coded_width, self.coded_height, self.format)?;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: self.coded_width,
            Height: self.coded_height,
            MipLevels: 1,
            ArraySize: 1,
            Format: self.format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        if self.sw_upload.as_ref().is_none_or(|(_, old)| *old != desc) {
            let mut tex = None;
            unsafe {
                gpu.device.CreateTexture2D(&desc, None, Some(&mut tex))?;
            }
            self.sw_upload = Some((tex.ok_or(E_FAIL)?, desc));
        }
        let (tex, _) = self.sw_upload.as_ref().unwrap();

        unsafe {
            // A read-only lock avoids copying the frame back on unlock. Validate both
            // planes against the allocation bounds, including any scanline offset.
            if let Ok(buf2d) = buffer.cast::<IMF2DBuffer2>() {
                let mut scanline = std::ptr::null_mut();
                let mut start = std::ptr::null_mut();
                let mut pitch = 0;
                let mut len = 0;
                if buf2d
                    .Lock2DSize(
                        MF2DBuffer_LockFlags_Read,
                        &mut scanline,
                        &mut pitch,
                        &mut start,
                        &mut len,
                    )
                    .is_ok()
                {
                    let valid = !start.is_null()
                        && (scanline as usize)
                            .checked_sub(start as usize)
                            .is_some_and(|offset| {
                                layout.fits(pitch, (len as usize).saturating_sub(offset))
                            });
                    if valid {
                        gpu.context
                            .UpdateSubresource(tex, 0, None, scanline.cast(), pitch as u32, 0);
                    }
                    buf2d.Unlock2D()?;
                    if valid {
                        return Ok((tex.clone(), desc));
                    }
                }
            }

            // Older 2D buffers do not expose allocation bounds via Lock2D. Ask MF
            // to pack the planes into a bounded reusable buffer instead.
            if let Ok(buf2d) = buffer.cast::<IMF2DBuffer>() {
                if buf2d.GetContiguousLength().ok() == Some(layout.packed_len) {
                    let size = layout.packed_len as usize;
                    self.sw_contig_buf
                        .try_reserve(size.saturating_sub(self.sw_contig_buf.len()))
                        .map_err(|_| E_OUTOFMEMORY)?;
                    self.sw_contig_buf.resize(size, 0);
                    if buf2d.ContiguousCopyTo(&mut self.sw_contig_buf).is_ok() {
                        gpu.context.UpdateSubresource(
                            tex,
                            0,
                            None,
                            self.sw_contig_buf.as_ptr().cast(),
                            layout.row_bytes,
                            0,
                        );
                        return Ok((tex.clone(), desc));
                    }
                }
            }

            let pitch = self.default_stride.unwrap_or(layout.row_bytes as i32);
            let mut ptr = std::ptr::null_mut();
            let mut max_len = 0;
            let mut cur_len = 0;
            buffer.Lock(&mut ptr, Some(&mut max_len), Some(&mut cur_len))?;
            let valid = !ptr.is_null() && layout.fits(pitch, cur_len.min(max_len) as usize);
            if valid {
                gpu.context
                    .UpdateSubresource(tex, 0, None, ptr.cast(), pitch as u32, 0);
            }
            buffer.Unlock()?;
            if !valid {
                return Err(MF_E_BUFFERTOOSMALL.into());
            }
        }
        Ok((tex.clone(), desc))
    }
}

struct SoftwareLayout {
    row_bytes: u32,
    rows: u32,
    packed_len: u32,
}

impl SoftwareLayout {
    fn new(width: u32, height: u32, format: DXGI_FORMAT) -> Result<Self> {
        // Both semi-planar 4:2:0 formats require even coded dimensions. P010
        // stores each component in a 16-bit word, including the interleaved UV plane.
        if width < 2 || height < 2 || (width | height) & 1 != 0 {
            return Err(MF_E_INVALIDMEDIATYPE.into());
        }
        let row_bytes = match format {
            DXGI_FORMAT_NV12 => width,
            DXGI_FORMAT_P010 => width.checked_mul(2).ok_or(MF_E_INVALIDMEDIATYPE)?,
            _ => return Err(MF_E_INVALIDMEDIATYPE.into()),
        };
        let rows = height.checked_add(height / 2).ok_or(MF_E_INVALIDMEDIATYPE)?;
        let packed_len = row_bytes.checked_mul(rows).ok_or(MF_E_INVALIDMEDIATYPE)?;
        Ok(Self {
            row_bytes,
            rows,
            packed_len,
        })
    }

    fn fits(&self, pitch: i32, available: usize) -> bool {
        pitch > 0
            && pitch as u32 >= self.row_bytes
            && (pitch as usize)
                .checked_mul(self.rows as usize)
                .is_some_and(|needed| needed <= available)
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

fn open_reader_with_fallback(
    path: &str,
    gpu: &GpuContext,
    preferred: ReaderMode,
) -> Result<(IMFSourceReader, MediaMetrics, ReaderMode)> {
    if gpu.has_video_support && preferred != ReaderMode::Software {
        if preferred == ReaderMode::DecodeOnly {
            if let Ok((reader, m)) = unsafe { open_source_reader(path, gpu, preferred) } {
                return Ok((reader, m, preferred));
            }
        }
        if let Ok((reader, m)) = unsafe { open_source_reader(path, gpu, ReaderMode::Hardware) } {
            return Ok((reader, m, ReaderMode::Hardware));
        }
    }
    let (reader, m) = unsafe { open_source_reader(path, gpu, ReaderMode::Software)? };
    Ok((reader, m, ReaderMode::Software))
}

unsafe fn open_source_reader(
    path: &str,
    gpu: &GpuContext,
    mode: ReaderMode,
) -> Result<(IMFSourceReader, MediaMetrics)> {
    let mut attrs: Option<IMFAttributes> = None;
    MFCreateAttributes(&mut attrs, 5)?;
    let attrs = attrs.unwrap();
    // Request low latency. The decoder still chooses its actual texture array size.
    let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);

    if mode != ReaderMode::Software {
        attrs.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &gpu.dxgi_manager)?;
        attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        if mode == ReaderMode::DecodeOnly {
            // MF may also request VIDEO_ENCODER by default. That combination prevents
            // direct presentation of decoder arrays on some drivers (e.g. Intel Arc).
            attrs.SetUINT32(&MF_SOURCE_READER_D3D11_BIND_FLAGS, D3D11_BIND_DECODER.0 as u32)?;
        }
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

    // Preserve HDR precision on the hardware path. Some decoders only offer
    // one of these two formats, so always read back the negotiated subtype.
    let (preferred, fallback) = if mode != ReaderMode::Software && native_cs.is_hdr() {
        (MFVideoFormat_P010, MFVideoFormat_NV12)
    } else {
        (MFVideoFormat_NV12, MFVideoFormat_P010)
    };
    let negotiate = |subtype: &GUID| -> Result<()> {
        let output = MFCreateMediaType()?;
        output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        output.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        reader.SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &output)
    };
    negotiate(&preferred).or_else(|_| negotiate(&fallback))?;
    let m = read_media_metrics(&reader, native_cs)?;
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
    format: DXGI_FORMAT,
    default_stride: Option<i32>,
    coded_width: u32,
    coded_height: u32,
    offset_x: u32,
    offset_y: u32,
    width: u32,
    height: u32,
    par_num: u32,
    par_den: u32,
    frame_rate: FrameRate,
    color_space: VideoColorSpace,
}

fn read_media_metrics(
    reader: &IMFSourceReader,
    fallback_cs: VideoColorSpace,
) -> Result<MediaMetrics> {
    unsafe {
        let mt = reader.GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32)?;
        let subtype = mt.GetGUID(&MF_MT_SUBTYPE)?;
        let format = if subtype == MFVideoFormat_NV12 {
            DXGI_FORMAT_NV12
        } else if subtype == MFVideoFormat_P010 {
            DXGI_FORMAT_P010
        } else {
            return Err(MF_E_INVALIDMEDIATYPE.into());
        };
        let default_stride = mt.GetUINT32(&MF_MT_DEFAULT_STRIDE).ok().map(|v| v as i32);
        let packed = mt.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let coded_width = (packed >> 32) as u32;
        let coded_height = packed as u32;
        if coded_width < 2 || coded_height < 2 {
            return Err(MF_E_INVALIDMEDIATYPE.into());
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

        let rate = mt.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or_default();
        let frame_rate = FrameRate::new((rate >> 32) as u32, rate as u32);

        let cs = if mt.GetUINT32(&MF_MT_YUV_MATRIX).is_ok()
            || mt.GetUINT32(&MF_MT_TRANSFER_FUNCTION).is_ok()
        {
            detect_color_space(&mt)
        } else {
            fallback_cs
        };

        Ok(MediaMetrics {
            format,
            default_stride,
            coded_width,
            coded_height,
            offset_x,
            offset_y,
            width: width.max(2),
            height: height.max(2),
            par_num,
            par_den,
            frame_rate,
            color_space: cs,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_arch = "x86_64")]
    #[test]
    #[ignore = "requires Intel oneVPL and TINYFLOW_TEST_4K_AVC (4K SDR AVC, at least 75 frames)"]
    fn direct_playback_holds_the_display_slice_and_recovers_at_the_next_pts() {
        use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MFSTARTUP_LITE, MF_VERSION};
        use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
        let Ok(path) = std::env::var("TINYFLOW_TEST_4K_AVC") else { return };
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            MFStartup(MF_VERSION, MFSTARTUP_LITE).unwrap();
        }
        {
            let gpu = GpuContext::new_for_display(true, None).unwrap();
            let mut decoder = VideoDecoder::open_paced(&path, &gpu, 10, 100).unwrap();
            let mut displayed = None;
            let mut timestamps = Vec::new();
            for i in 0..75 {
                let frame = decoder.read_next_frame(&gpu).unwrap().unwrap();
                assert!(decoder.vpl.is_some() && frame.is_hw_decode);
                let lease = frame.slice_lease.as_ref().unwrap();
                if let Some(ref previous) = displayed {
                    assert!(!std::sync::Arc::ptr_eq(previous, lease));
                }
                if i % 3 == 0 {
                    displayed = Some(lease.clone());
                }
                timestamps.push(frame.timestamp_hns);
            }
            assert!(timestamps.windows(2).all(|pair| pair[0] < pair[1]));
            decoder.resume_after_pause(timestamps[20], crate::config::PlaybackMode::LowUsage).unwrap();
            let resumed = decoder.read_next_frame(&gpu).unwrap().unwrap();
            assert_eq!(resumed.timestamp_hns, timestamps[20]);
            decoder.vpl.as_mut().unwrap().reset(false);
            let recovered = decoder.read_next_frame(&gpu).unwrap().unwrap();
            assert!(decoder.vpl.is_none() && recovered.is_hw_decode);
            assert_eq!(recovered.timestamp_hns, timestamps[21]);
        }
        unsafe {
            MFShutdown().unwrap();
            CoUninitialize();
        }
    }

    #[test]
    fn decoder_array_payload_requires_a_visible_hardware_pool() {
        let mut desc = D3D11_TEXTURE2D_DESC {
            Width: 3840,
            Height: 2160,
            ArraySize: 11,
            MipLevels: 1,
            Format: DXGI_FORMAT_NV12,
            BindFlags: D3D11_BIND_DECODER.0 as u32,
            ..Default::default()
        };
        desc.SampleDesc.Count = 1;
        assert_eq!(decoder_array_bytes(&desc), Some(11 * 12_441_600));
        desc.Format = DXGI_FORMAT_P010;
        assert_eq!(decoder_array_bytes(&desc), Some(11 * 24_883_200));
        desc.ArraySize = 1;
        assert_eq!(decoder_array_bytes(&desc), None);
        desc.ArraySize = 8;
        desc.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
        assert_eq!(decoder_array_bytes(&desc), None);
    }

    #[test]
    fn software_upload_accounts_for_bit_depth_and_pitch() {
        let nv12 = SoftwareLayout::new(1920, 1088, DXGI_FORMAT_NV12).unwrap();
        let p010 = SoftwareLayout::new(1920, 1088, DXGI_FORMAT_P010).unwrap();
        assert_eq!(nv12.packed_len, 1920 * 1632);
        assert_eq!(p010.packed_len, nv12.packed_len * 2);
        assert!(nv12.fits(1920, nv12.packed_len as usize));
        assert!(!p010.fits(1920, p010.packed_len as usize));
        assert!(p010.fits(4096, 4096 * 1632));
        assert!(!p010.fits(4096, 4096 * 1632 - 1));
        assert!(!p010.fits(-4096, 4096 * 1632));
    }

    #[test]
    fn software_upload_rejects_invalid_or_overflowing_dimensions() {
        assert!(SoftwareLayout::new(1920, 1081, DXGI_FORMAT_NV12).is_err());
        assert!(SoftwareLayout::new(u32::MAX - 1, 2, DXGI_FORMAT_P010).is_err());
        assert!(SoftwareLayout::new(2, u32::MAX - 1, DXGI_FORMAT_NV12).is_err());
        assert!(SoftwareLayout::new(65536, 65536, DXGI_FORMAT_NV12).is_err());
    }
}
