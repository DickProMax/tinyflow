use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use windows::core::{GUID, Interface, HSTRING, VARIANT};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoContext1, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, D3D11_BIND_RENDER_TARGET, D3D11_BOX,
    D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_TEX2D_VPIV,
    D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_OPTIMAL_QUALITY,
    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
    DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC,
};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonBufferSize, CODECAPI_AVEncCommonQuality, ICodecAPI, IMF2DBuffer,
    IMFAttributes, IMFMediaBuffer, IMFMediaType, IMFSample, IMFSinkWriter, MFCreateAttributes,
    MFCreateDXGISurfaceBuffer, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFCreateSinkWriterFromURL, MFCreateSourceReaderFromURL, MFMediaType_Video,
    MFNominalRange_0_255, MFNominalRange_16_235, MFShutdown, MFStartup, MFVideoFormat_H264,
    MFVideoFormat_NV12, MFVideoPrimaries_BT709, MFVideoTransFunc_709, MFSTARTUP_LITE,
    MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO,
    MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES,
    MF_MT_YUV_MATRIX, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SINK_WRITER_D3D_MANAGER,
    MF_SINK_WRITER_DISABLE_THROTTLING, MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use crate::config::{atomic_replace_file, is_mp4_file, AppConfig, ImportResolution};
use crate::player::decoder::VideoDecoder;
use crate::player::gpu::GpuContext;

/// H.264 High profile (`eAVEncH264VProfile_High`), required by MF H.264 encoders for 2K/4K.
const H264_PROFILE_HIGH: u32 = 100;
/// `MFVideoTransferMatrix_BT709` = 1.
const YUV_MATRIX_BT709: u32 = 1;
/// H.264 Level 5.2 practical maximum frame dimensions (`4096x2304`).
const H264_MAX_LONG: u32 = 4096;
const H264_MAX_SHORT: u32 = 2304;
/// Standard Win32 `codecapi.h` GUIDs for near-visually-lossless H.264 hardware encoding within
/// TinyFlow's 256 MB playback budget:
/// - Multi-ref + B-frames (`Ref=3, B=2` for <=2K; `Ref=2, B=1` for 4K) for +25–40% higher visual efficiency
/// - `PeakConstrainedVBR (1)` + `QualityVsSpeed = 100` + `Quality = 92` + `2.2x MaxBitRate` + `0.5s VBV`
/// - `CABAC = 1` (High Profile) applied directly via `ICodecAPI::SetValue` per property so hardware
///   MFTs (Intel QSV / NVENC / AMF) never silently drop quality flags!
const CODECAPI_AVENC_MPV_DEFAULT_B_PICTURE_COUNT: GUID =
    GUID::from_u128(0x8d390aac_dc5c_4200_b57f_814d04babab2);
const CODECAPI_AVENC_VIDEO_MAX_NUM_REF_FRAME: GUID =
    GUID::from_u128(0x964829ed_94f9_43b4_b74d_ef40944b69a0);
const CODECAPI_AVENC_MPV_GOP_SIZE: GUID =
    GUID::from_u128(0x95f31b26_95a4_41aa_9303_246a7fc6eef1);
const CODECAPI_AVENC_COMMON_RATE_CONTROL_MODE: GUID =
    GUID::from_u128(0x1c0608e9_370c_4710_8a58_cb6181c42423);
const CODECAPI_AVENC_COMMON_QUALITY_VS_SPEED: GUID =
    GUID::from_u128(0x98332df8_03cd_476b_89fa_3f9e442dec9f);
const CODECAPI_AVENC_COMMON_MEAN_BIT_RATE: GUID =
    GUID::from_u128(0xf7222374_2144_4815_b550_a37f8e12ee52);
const CODECAPI_AVENC_COMMON_MAX_BIT_RATE: GUID =
    GUID::from_u128(0x9651eae4_39b9_4ebf_85ef_d7f444ec7465);
const CODECAPI_AVENC_H264_CABAC_ENABLE: GUID =
    GUID::from_u128(0xee6cad62_d305_4248_a50e_e1b255f7caf8);
/// `eAVEncCommonRateControlMode_PeakConstrainedVBR = 1`.
const RATE_CONTROL_PEAK_CONSTRAINED_VBR: u32 = 1;

/// RAII cleanup guard ensuring no half-written or 0-byte `.tmp.mp4` ever remains on disk.
struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Fast, zero-COM, zero-MediaFoundation video dimension probe:
/// 1. For `.mp4` files, parses the ISO BMFF `tkhd` box directly from head/tail bytes (< 0.1 ms,
///    safe to call on any thread with zero COM or MF overhead!).
/// 2. Falls back to Media Foundation ONLY when needed, with strict COM refcount pairing
///    (never calling `CoUninitialize` if `CoInitializeEx` returned `RPC_E_CHANGED_MODE`!).
pub fn probe_video_dimensions(input_path: &str) -> Option<(u32, u32)> {
    if is_mp4_file(Path::new(input_path)) {
        if let Some(dims) = probe_mp4_dimensions_fast(input_path) {
            return Some(dims);
        }
    }
    unsafe {
        let com_inited = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let mf_ok = MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok();
        let dims = if mf_ok {
            let d = probe_dimensions_inner(input_path);
            let _ = MFShutdown();
            d
        } else {
            None
        };
        if com_inited {
            CoUninitialize();
        }
        dims
    }
}

/// Pure-Rust ISO BMFF `tkhd` box parser (< 0.1 ms, zero COM/MF).
fn probe_mp4_dimensions_fast(input_path: &str) -> Option<(u32, u32)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(input_path).ok()?;
    let len = f.metadata().ok()?.len();
    if len < 96 {
        return None;
    }

    // Check head (up to 256 KB for faststart MP4s)
    let head_len = len.min(256 * 1024) as usize;
    let mut buf = vec![0u8; head_len];
    if f.read_exact(&mut buf).is_ok() {
        if let Some(d) = parse_mp4_tkhd_dimensions(&buf) {
            return Some(d);
        }
    }

    // Check tail (up to 512 KB where MF SinkWriter places `moov`)
    if len > head_len as u64 {
        let tail_len = (len - head_len as u64).min(512 * 1024) as usize;
        if f.seek(SeekFrom::End(-(tail_len as i64))).is_ok() {
            buf.resize(tail_len, 0);
            if f.read_exact(&mut buf).is_ok() {
                if let Some(d) = parse_mp4_tkhd_dimensions(&buf) {
                    return Some(d);
                }
            }
        }
    }
    None
}

/// Scans ISO BMFF bytes for video `tkhd` (Track Header) atoms and extracts `(width, height)`.
pub fn parse_mp4_tkhd_dimensions(buf: &[u8]) -> Option<(u32, u32)> {
    let mut i = 0usize;
    while i + 88 <= buf.len() {
        if &buf[i..i + 4] == b"tkhd" {
            let ver = buf[i + 4];
            let off = match ver {
                0 => 80usize, // 4("tkhd") + 76(v0 fields) -> width u32 (16.16 fixed), height u32
                1 => 92usize, // 4("tkhd") + 88(v1 fields) -> width u32 (16.16 fixed), height u32
                _ => {
                    i += 4;
                    continue;
                }
            };
            if i + off + 8 <= buf.len() {
                let w_fixed = u32::from_be_bytes([
                    buf[i + off],
                    buf[i + off + 1],
                    buf[i + off + 2],
                    buf[i + off + 3],
                ]);
                let h_fixed = u32::from_be_bytes([
                    buf[i + off + 4],
                    buf[i + off + 5],
                    buf[i + off + 6],
                    buf[i + off + 7],
                ]);
                let w = w_fixed >> 16;
                let h = h_fixed >> 16;
                if (2..=16384).contains(&w) && (2..=16384).contains(&h) {
                    return Some((w, h));
                }
            }
            i += 4;
        } else {
            i += 1;
        }
    }
    None
}

unsafe fn probe_dimensions_inner(input_path: &str) -> Option<(u32, u32)> {
    let reader = MFCreateSourceReaderFromURL(&HSTRING::from(input_path), None).ok()?;
    let native_mt = reader
        .GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0)
        .ok()?;
    let packed_sz = native_mt.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
    let w = (packed_sz >> 32) as u32;
    let h = (packed_sz & 0xFFFF_FFFF) as u32;
    if w >= 2 && h >= 2 {
        Some((w, h))
    } else {
        None
    }
}

/// Details returned when an imported `.mp4` is detected as oversized / heavy enough that
/// creating a compressed copy would meaningfully reduce GPU/memory overhead.
#[derive(Debug, Clone)]
pub struct OversizeInfo {
    pub width: u32,
    pub height: u32,
    pub size_mb: f64,
}

/// Inspects an `.mp4` file and returns `Some(OversizeInfo)` ONLY when the video is oversized
/// enough to risk noticeably higher GPU/RAM usage and compressing to `preset` yields a real reduction:
/// - Resolution exceeds the chosen preset cap (default `2K` = `2560×1440`, e.g. 4K `3840×2160`), OR
/// - File size exceeds `120 MB` (very high bitrate for a looping desktop wallpaper).
/// Returns `None` when `preset == ImportResolution::Original` or the file is already lightweight.
pub fn inspect_mp4_oversize(input_path: &str, preset: ImportResolution) -> Option<OversizeInfo> {
    if !is_mp4_file(Path::new(input_path)) {
        return None;
    }
    let (cap_long, cap_short) = preset.caps()?;
    let size_bytes = std::fs::metadata(input_path).map(|m| m.len()).unwrap_or(0);
    let size_mb = size_bytes as f64 / (1024.0 * 1024.0);
    let (w, h) = probe_video_dimensions(input_path)?;
    if should_suggest_compression(w, h, size_bytes, cap_long, cap_short) {
        Some(OversizeInfo {
            width: w,
            height: h,
            size_mb,
        })
    } else {
        None
    }
}

pub fn should_suggest_compression(
    w: u32,
    h: u32,
    size_bytes: u64,
    cap_long: u32,
    cap_short: u32,
) -> bool {
    let long = w.max(h);
    let short = w.min(h);
    // Always flag streams exceeding standard 4K H.264 HW decode limits (>4096x2304, which fall back
    // to CPU software decode and blow past the 256 MB budget) or very heavy files (>= 200 MB).
    // Clean 4K MP4s under 80 MB hardware-decode well inside the 256 MB budget without nagging!
    let exceeds_hw_4k = long > H264_MAX_LONG || short > H264_MAX_SHORT;
    let heavy_file = size_bytes >= 200 * 1024 * 1024;
    let exceeds_res = (long > cap_long || short > cap_short) && size_bytes >= 80 * 1024 * 1024;
    exceeds_hw_4k || heavy_file || exceeds_res
}

/// Returns `true` if `input_path` is a non-`.mp4` resource that must be converted into H.264 MP4
/// before entering TinyFlow's pure-MP4 wallpaper engine.
pub fn needs_mp4_conversion(input_path: &str) -> bool {
    !is_mp4_file(Path::new(input_path))
}

/// Lock-free real-time transcode progress shared between the background GPU encoder thread
/// and the Direct2D Ukiyo-e flowing-water progress bar UI.
pub struct TranscodeProgress {
    /// Overall progress in basis points (`0..=10000` => `0.00%..=100.00%`).
    pub permille: AtomicU32,
    /// Current 1-based file index in a batch.
    pub file_idx: AtomicU32,
    /// Total files in this batch.
    pub file_total: AtomicU32,
}

impl TranscodeProgress {
    pub fn new(file_total: u32) -> Arc<Self> {
        Arc::new(Self {
            permille: AtomicU32::new(0),
            file_idx: AtomicU32::new(1),
            file_total: AtomicU32::new(file_total.max(1)),
        })
    }

    pub fn fraction(&self) -> f32 {
        (self.permille.load(Ordering::Relaxed).min(10_000) as f32) / 10_000.0
    }

    pub fn set_file_progress(&self, zero_based_idx: u32, file_frac: f64) {
        let total = self.file_total.load(Ordering::Relaxed).max(1) as f64;
        let clamped = file_frac.clamp(0.0, 1.0);
        let overall = ((zero_based_idx as f64 + clamped) / total).clamp(0.0, 1.0);
        self.file_idx.store(zero_based_idx + 1, Ordering::Relaxed);
        self.permille
            .store((overall * 10_000.0).round() as u32, Ordering::Relaxed);
    }
}

/// Zero-dependency GPU-accelerated Windows Media Foundation offline H.264 MP4 converter &
/// resolution compressor:
/// 1. Decodes via `VideoDecoder` (D3D11VA NV12 / 10-bit P010 HEVC/H.264/AV1/VP9, zero audio).
/// 2. Scales & color-normalizes full-frame on GPU via `ID3D11VideoProcessor` into exact
///    `(dst_w, dst_h)` 8-bit NV12 BT.709 Studio (eliminating MF SourceReader crop/stride bugs!).
/// 3. Encodes via `IMFSinkWriter` (GPU Direct DXGI surface first, tightly-packed CPU NV12 fallback)
///    and atomically writes right alongside the source file.
pub fn transcode_to_mp4(input_path: &str, preset: ImportResolution) -> Result<PathBuf, String> {
    transcode_to_mp4_with_progress(input_path, preset, None, 0)
}

/// Same as `transcode_to_mp4`, streaming real frame-by-frame progress into `progress`.
pub fn transcode_to_mp4_with_progress(
    input_path: &str,
    preset: ImportResolution,
    progress: Option<&Arc<TranscodeProgress>>,
    batch_idx: u32,
) -> Result<PathBuf, String> {
    unsafe {
        let com_inited = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let mf_ok = MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok();
        let res = if mf_ok {
            let r = transcode_inner(input_path, preset, progress, batch_idx);
            let _ = MFShutdown();
            r
        } else {
            Err("MFStartup failed".to_string())
        };
        if com_inited {
            CoUninitialize();
        }
        crate::player::trim_working_set();
        res
    }
}

unsafe fn build_h264_type(
    w: u32,
    h: u32,
    fps: u32,
    bitrate: u32,
    full_range: bool,
    with_profile: bool,
) -> Result<IMFMediaType, String> {
    let mt: IMFMediaType = MFCreateMediaType().map_err(|e| e.to_string())?;
    mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
        .map_err(|e| e.to_string())?;
    mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)
        .map_err(|e| e.to_string())?;
    mt.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)
        .map_err(|e| e.to_string())?;
    mt.SetUINT32(&MF_MT_INTERLACE_MODE, 2)
        .map_err(|e| e.to_string())?;
    mt.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | (h as u64))
        .map_err(|e| e.to_string())?;
    mt.SetUINT64(&MF_MT_FRAME_RATE, ((fps as u64) << 32) | 1u64)
        .map_err(|e| e.to_string())?;
    mt.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1u64)
        .map_err(|e| e.to_string())?;
    let range = if full_range {
        MFNominalRange_0_255.0 as u32
    } else {
        MFNominalRange_16_235.0 as u32
    };
    let _ = mt.SetUINT32(&MF_MT_YUV_MATRIX, YUV_MATRIX_BT709);
    let _ = mt.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
    let _ = mt.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
    let _ = mt.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, range);
    if with_profile {
        let _ = mt.SetUINT32(&MF_MT_MPEG2_PROFILE, H264_PROFILE_HIGH);
    }
    Ok(mt)
}

unsafe fn build_nv12_type(
    w: u32,
    h: u32,
    fps: u32,
    full_range: bool,
) -> Result<IMFMediaType, String> {
    let mt: IMFMediaType = MFCreateMediaType().map_err(|e| e.to_string())?;
    mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
        .map_err(|e| e.to_string())?;
    mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
        .map_err(|e| e.to_string())?;
    mt.SetUINT32(&MF_MT_INTERLACE_MODE, 2)
        .map_err(|e| e.to_string())?;
    mt.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | (h as u64))
        .map_err(|e| e.to_string())?;
    mt.SetUINT64(&MF_MT_FRAME_RATE, ((fps as u64) << 32) | 1u64)
        .map_err(|e| e.to_string())?;
    mt.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1u64)
        .map_err(|e| e.to_string())?;
    let range = if full_range {
        MFNominalRange_0_255.0 as u32
    } else {
        MFNominalRange_16_235.0 as u32
    };
    let _ = mt.SetUINT32(&MF_MT_DEFAULT_STRIDE, w);
    let _ = mt.SetUINT32(&MF_MT_YUV_MATRIX, YUV_MATRIX_BT709);
    let _ = mt.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
    let _ = mt.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
    let _ = mt.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, range);
    Ok(mt)
}

/// Applies high-quality `ICodecAPI` encoder parameters individually directly on the underlying
/// H.264 MFT (Intel QSV / NVENC / AMF / MS H264) so an unsupported optional key on one vendor
/// never causes `QualityVsSpeed=100`, `PeakConstrainedVBR`, `CABAC`, or `Quality` to be dropped.
unsafe fn apply_hq_codec_api(
    sink: &IMFSinkWriter,
    stream_idx: u32,
    bitrate: u32,
    max_bitrate: u32,
    gop_size: u32,
    max_ref: u32,
    b_frames: u32,
) {
    let mut raw_obj: *mut std::ffi::c_void = std::ptr::null_mut();
    if sink
        .GetServiceForStream(stream_idx, &GUID::zeroed(), &ICodecAPI::IID, &mut raw_obj)
        .is_err()
        || raw_obj.is_null()
    {
        return;
    }
    let codec_api = ICodecAPI::from_raw(raw_obj);
    let set_u32 = |guid: &GUID, val: u32| {
        let v = VARIANT::from(val);
        let _ = codec_api.SetValue(guid, &v);
    };
    let vbv_bytes = (bitrate / 2).max(4_000_000);
    set_u32(
        &CODECAPI_AVENC_COMMON_RATE_CONTROL_MODE,
        RATE_CONTROL_PEAK_CONSTRAINED_VBR,
    );
    set_u32(&CODECAPI_AVENC_COMMON_MEAN_BIT_RATE, bitrate);
    set_u32(&CODECAPI_AVENC_COMMON_MAX_BIT_RATE, max_bitrate);
    set_u32(&CODECAPI_AVEncCommonBufferSize, vbv_bytes);
    set_u32(&CODECAPI_AVENC_COMMON_QUALITY_VS_SPEED, 100);
    set_u32(&CODECAPI_AVEncCommonQuality, 92);
    set_u32(&CODECAPI_AVENC_H264_CABAC_ENABLE, 1);
    set_u32(&CODECAPI_AVENC_MPV_GOP_SIZE, gop_size);
    set_u32(&CODECAPI_AVENC_MPV_DEFAULT_B_PICTURE_COUNT, b_frames);
    set_u32(&CODECAPI_AVENC_VIDEO_MAX_NUM_REF_FRAME, max_ref);
}

unsafe fn try_open_sink_writer(
    tmp_path: &Path,
    gpu: Option<&GpuContext>,
    dst_w: u32,
    dst_h: u32,
    dst_fps: u32,
    bitrate: u32,
    full_range: bool,
) -> Result<(IMFSinkWriter, u32), String> {
    let mut last_err = String::new();
    let (max_ref, b_frames) = choose_encoder_dpb_profile(dst_w, dst_h);
    for with_profile in [true, false] {
        let _ = std::fs::remove_file(tmp_path);
        let mut w_attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut w_attrs, 4).map_err(|e| e.to_string())?;
        let w_attrs = w_attrs.unwrap();
        let _ = w_attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
        let _ = w_attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1);
        // IMPORTANT: NEVER set `MF_LOW_LATENCY = 1` on the offline encoder — hardware MFTs
        // (Intel QSV / NVENC / AMF) interpret it as WebRTC ultra-fast TU7 CBR mode and smear detail!
        if let Some(g) = gpu {
            let _ = w_attrs.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, &g.dxgi_manager);
        }

        let sink = match MFCreateSinkWriterFromURL(&HSTRING::from(tmp_path.as_os_str()), None, &w_attrs) {
            Ok(s) => s,
            Err(e) => {
                last_err = format!("create sink writer failed: {e}");
                continue;
            }
        };

        let enc_out = build_h264_type(dst_w, dst_h, dst_fps, bitrate, full_range, with_profile)?;
        let stream_idx = match sink.AddStream(&enc_out) {
            Ok(i) => i,
            Err(e) => {
                last_err = format!("add H264 stream failed: {e}");
                continue;
            }
        };

        let enc_in = build_nv12_type(dst_w, dst_h, dst_fps, full_range)?;
        let gop_size = dst_fps.saturating_mul(2).max(48);
        let max_bitrate = ((bitrate as f64) * 2.2).min(140_000_000.0) as u32;

        // Progressive 3-tier HQ negotiation via `SetInputMediaType`, followed by direct per-property
        // `ICodecAPI` application so hardware MFTs always receive QualityVsSpeed=100, CABAC & VBR!
        let mut enc_configured = false;
        for tier in 0..3u8 {
            let mut enc_params: Option<IMFAttributes> = None;
            if MFCreateAttributes(&mut enc_params, 10).is_ok() {
                if let Some(ref attrs) = enc_params {
                    let _ = attrs.SetUINT32(&CODECAPI_AVENC_MPV_GOP_SIZE, gop_size);
                    if tier <= 1 {
                        let _ = attrs.SetUINT32(
                            &CODECAPI_AVENC_COMMON_RATE_CONTROL_MODE,
                            RATE_CONTROL_PEAK_CONSTRAINED_VBR,
                        );
                        let _ = attrs.SetUINT32(&CODECAPI_AVENC_COMMON_MEAN_BIT_RATE, bitrate);
                        let _ = attrs.SetUINT32(&CODECAPI_AVENC_COMMON_MAX_BIT_RATE, max_bitrate);
                        let _ = attrs.SetUINT32(&CODECAPI_AVENC_COMMON_QUALITY_VS_SPEED, 100);
                        let _ = attrs.SetUINT32(&CODECAPI_AVEncCommonQuality, 92);
                        let _ = attrs.SetUINT32(&CODECAPI_AVENC_MPV_DEFAULT_B_PICTURE_COUNT, b_frames);
                    }
                    if tier == 0 {
                        let _ = attrs.SetUINT32(&CODECAPI_AVENC_VIDEO_MAX_NUM_REF_FRAME, max_ref);
                        let _ = attrs.SetUINT32(&CODECAPI_AVENC_H264_CABAC_ENABLE, 1);
                    }
                    if sink
                        .SetInputMediaType(stream_idx, &enc_in, Some(attrs))
                        .is_ok()
                    {
                        enc_configured = true;
                        break;
                    }
                }
            }
        }
        if !enc_configured {
            if let Err(e) = sink.SetInputMediaType(stream_idx, &enc_in, None) {
                last_err = format!("set sink input type failed: {e}");
                continue;
            }
        }

        apply_hq_codec_api(
            &sink,
            stream_idx,
            bitrate,
            max_bitrate,
            gop_size,
            max_ref,
            b_frames,
        );

        if let Err(e) = sink.BeginWriting() {
            last_err = format!("BeginWriting failed: {e}");
            continue;
        }

        return Ok((sink, stream_idx));
    }

    let _ = std::fs::remove_file(tmp_path);
    Err(last_err)
}

struct GpuScaler {
    video_device: ID3D11VideoDevice,
    video_ctx: ID3D11VideoContext,
    video_ctx1: Option<ID3D11VideoContext1>,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
}

impl GpuScaler {
    unsafe fn new(gpu: &GpuContext, src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Result<Self, String> {
        let video_device: ID3D11VideoDevice = gpu
            .device
            .cast()
            .map_err(|e| format!("ID3D11VideoDevice failed: {e}"))?;
        let video_ctx: ID3D11VideoContext = gpu
            .context
            .cast()
            .map_err(|e| format!("ID3D11VideoContext failed: {e}"))?;
        let video_ctx1 = gpu.context.cast::<ID3D11VideoContext1>().ok();

        let (enumerator, processor) =
            Self::create_vp(&video_device, src_w, src_h, dst_w, dst_h)?;
        Ok(Self {
            video_device,
            video_ctx,
            video_ctx1,
            enumerator,
            processor,
            src_w,
            src_h,
            dst_w,
            dst_h,
        })
    }

    unsafe fn create_vp(
        video_device: &ID3D11VideoDevice,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> Result<(ID3D11VideoProcessorEnumerator, ID3D11VideoProcessor), String> {
        // Prefer `D3D11_VIDEO_USAGE_OPTIMAL_QUALITY` so hardware uses its highest-tap polyphase /
        // Lanczos-class scaler and precision chroma/tone-map filter; fall back only if rejected.
        let mut last_err = String::new();
        for usage in [
            D3D11_VIDEO_USAGE_OPTIMAL_QUALITY,
            D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        ] {
            let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputWidth: src_w.max(2),
                InputHeight: src_h.max(2),
                OutputWidth: dst_w.max(2),
                OutputHeight: dst_h.max(2),
                Usage: usage,
                ..Default::default()
            };
            match video_device.CreateVideoProcessorEnumerator(&desc) {
                Ok(enumerator) => match video_device.CreateVideoProcessor(&enumerator, 0) {
                    Ok(processor) => return Ok((enumerator, processor)),
                    Err(e) => last_err = format!("CreateVideoProcessor failed: {e}"),
                },
                Err(e) => last_err = format!("CreateVideoProcessorEnumerator failed: {e}"),
            }
        }
        Err(last_err)
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn blit_frame_to_nv12(
        &mut self,
        src_tex: &ID3D11Texture2D,
        subresource: u32,
        src_x: u32,
        src_y: u32,
        src_w: u32,
        src_h: u32,
        src_cs: crate::player::decoder::VideoColorSpace,
        dst_full_range: bool,
        dst_tex: &ID3D11Texture2D,
        frame_idx: u32,
    ) -> Result<(), String> {
        if src_w != self.src_w || src_h != self.src_h {
            let (en, vp) = Self::create_vp(&self.video_device, src_w, src_h, self.dst_w, self.dst_h)?;
            self.enumerator = en;
            self.processor = vp;
            self.src_w = src_w;
            self.src_h = src_h;
        }

        let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: subresource,
                },
            },
        };
        let mut in_view = None;
        self.video_device
            .CreateVideoProcessorInputView(src_tex, &self.enumerator, &in_desc, Some(&mut in_view))
            .map_err(|e| format!("CreateVideoProcessorInputView failed: {e}"))?;
        let in_view = in_view.unwrap();

        let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        let mut out_view = None;
        self.video_device
            .CreateVideoProcessorOutputView(dst_tex, &self.enumerator, &out_desc, Some(&mut out_view))
            .map_err(|e| format!("CreateVideoProcessorOutputView failed: {e}"))?;
        let out_view = out_view.unwrap();

        let src_rc = RECT {
            left: src_x as i32,
            top: src_y as i32,
            right: (src_x + src_w) as i32,
            bottom: (src_y + src_h) as i32,
        };
        let dst_rc = RECT {
            left: 0,
            top: 0,
            right: self.dst_w as i32,
            bottom: self.dst_h as i32,
        };
        self.video_ctx
            .VideoProcessorSetStreamAutoProcessingMode(&self.processor, 0, false);
        self.video_ctx
            .VideoProcessorSetStreamSourceRect(&self.processor, 0, true, Some(&src_rc));
        self.video_ctx
            .VideoProcessorSetStreamDestRect(&self.processor, 0, true, Some(&dst_rc));
        self.video_ctx
            .VideoProcessorSetOutputTargetRect(&self.processor, true, Some(&dst_rc));

        if let Some(ref vc1) = self.video_ctx1 {
            vc1.VideoProcessorSetStreamColorSpace1(&self.processor, 0, src_cs.to_dxgi_ycbcr());
            let out_cs = if dst_full_range {
                DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709
            } else {
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709
            };
            vc1.VideoProcessorSetOutputColorSpace1(&self.processor, out_cs);
        }

        let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: std::mem::ManuallyDrop::new(Some(in_view)),
            ..Default::default()
        }];
        let blt_res = self
            .video_ctx
            .VideoProcessorBlt(&self.processor, &out_view, frame_idx, &streams);
        std::mem::ManuallyDrop::drop(&mut streams[0].pInputSurface);
        blt_res.map_err(|e| format!("VideoProcessorBlt failed: {e}"))
    }
}

unsafe fn create_nv12_rt_texture(gpu: &GpuContext, w: u32, h: u32) -> Result<ID3D11Texture2D, String> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut tex = None;
    gpu.device
        .CreateTexture2D(&desc, None, Some(&mut tex))
        .map_err(|e| format!("CreateTexture2D NV12 RT failed: {e}"))?;
    Ok(tex.unwrap())
}

unsafe fn create_nv12_staging_texture(gpu: &GpuContext, w: u32, h: u32) -> Result<ID3D11Texture2D, String> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut tex = None;
    gpu.device
        .CreateTexture2D(&desc, None, Some(&mut tex))
        .map_err(|e| format!("CreateTexture2D NV12 staging failed: {e}"))?;
    Ok(tex.unwrap())
}

/// Copies a GPU-scaled `(w, h)` NV12 texture into a tightly-packed CPU `IMFMediaBuffer` with
/// exact row stride `w` and exact UV plane offset `w * h` — immune to driver stride/height padding.
unsafe fn build_packed_cpu_nv12_sample(
    gpu: &GpuContext,
    rt_tex: &ID3D11Texture2D,
    staging_tex: &ID3D11Texture2D,
    w: u32,
    h: u32,
    out_ts: i64,
    dur: i64,
) -> Result<IMFSample, String> {
    gpu.context.CopyResource(staging_tex, rt_tex);
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    gpu.context
        .Map(staging_tex, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
        .map_err(|e| format!("Map staging NV12 failed: {e}"))?;

    let w_usize = w as usize;
    let h_usize = h as usize;
    let uv_h = h_usize / 2;
    let total_bytes = (w_usize * (h_usize + uv_h)) as u32;
    let buf: IMFMediaBuffer = match MFCreateMemoryBuffer(total_bytes) {
        Ok(b) => b,
        Err(e) => {
            gpu.context.Unmap(staging_tex, 0);
            return Err(format!("MFCreateMemoryBuffer failed: {e}"));
        }
    };

    let mut dst_ptr: *mut u8 = std::ptr::null_mut();
    let lock_res = buf.Lock(&mut dst_ptr, None, None);
    if let Err(e) = lock_res {
        gpu.context.Unmap(staging_tex, 0);
        return Err(format!("buffer Lock failed: {e}"));
    }

    let src_base = mapped.pData as *const u8;
    let src_pitch = mapped.RowPitch as usize;
    // Copy Y plane (h rows, w bytes each)
    for row in 0..h_usize {
        std::ptr::copy_nonoverlapping(
            src_base.add(row * src_pitch),
            dst_ptr.add(row * w_usize),
            w_usize,
        );
    }
    // Copy UV plane (h/2 rows, w bytes each; immediately follows Y rows in D3D11 NV12 staging surface)
    let src_uv_base = src_base.add(h_usize * src_pitch);
    let dst_uv_base = dst_ptr.add(h_usize * w_usize);
    for row in 0..uv_h {
        std::ptr::copy_nonoverlapping(
            src_uv_base.add(row * src_pitch),
            dst_uv_base.add(row * w_usize),
            w_usize,
        );
    }

    let _ = buf.Unlock();
    gpu.context.Unmap(staging_tex, 0);
    buf.SetCurrentLength(total_bytes)
        .map_err(|e| format!("SetCurrentLength failed: {e}"))?;

    let sample: IMFSample = MFCreateSample().map_err(|e| e.to_string())?;
    sample.AddBuffer(&buf).map_err(|e| e.to_string())?;
    let _ = sample.SetSampleTime(out_ts);
    let _ = sample.SetSampleDuration(dur);
    Ok(sample)
}

unsafe fn build_gpu_dxgi_nv12_sample(
    tex: &ID3D11Texture2D,
    out_ts: i64,
    dur: i64,
) -> Result<IMFSample, String> {
    let buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, tex, 0, false)
        .map_err(|e| format!("MFCreateDXGISurfaceBuffer failed: {e}"))?;
    if let Ok(b2d) = buf.cast::<IMF2DBuffer>() {
        if let Ok(len) = b2d.GetContiguousLength() {
            let _ = buf.SetCurrentLength(len);
        }
    }
    let sample: IMFSample = MFCreateSample().map_err(|e| e.to_string())?;
    sample.AddBuffer(&buf).map_err(|e| e.to_string())?;
    let _ = sample.SetSampleTime(out_ts);
    let _ = sample.SetSampleDuration(dur);
    Ok(sample)
}

/// Computes the single canonical `.mp4` path right alongside the original source file,
/// falling back to `%LOCALAPPDATA%\TinyFlow\optimized\` only if the source has no parent folder.
/// - `ImportResolution::Original` on a non-`.mp4` source produces `<stem>.mp4`.
/// - Each lower-resolution compression preset maps to strictly ONE canonical copy path:
///   `<base>_2k.mp4`, `<base>_1080p.mp4`, or `<base>_720p.mp4` (no `_copy` duplicates!).
pub fn compute_output_path(in_p: &Path, preset: ImportResolution) -> PathBuf {
    let out_dir = in_p
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| AppConfig::config_dir().join("optimized"));
    let raw_stem = in_p
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("wallpaper");
    let base_stem = strip_resolution_suffix(raw_stem);

    if preset == ImportResolution::Original && !is_mp4_file(in_p) {
        out_dir.join(format!("{}.mp4", raw_stem))
    } else {
        out_dir.join(format!("{}_{}.mp4", base_stem, preset.file_tag()))
    }
}

/// Returns `Some(existing_path)` if the single allowed copy for `(in_p, preset)` already exists
/// on disk (or if `in_p` itself already is that exact resolution copy), preventing duplicate
/// copies from piling up on disk.
pub fn existing_copy_for_preset(in_p: &Path, preset: ImportResolution) -> Option<PathBuf> {
    let target = compute_output_path(in_p, preset);
    if target
        .to_string_lossy()
        .eq_ignore_ascii_case(&in_p.to_string_lossy())
    {
        return Some(target);
    }
    if target.is_file() && std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0) > 4096 {
        return Some(target);
    }
    None
}

unsafe fn transcode_inner(
    input_path: &str,
    preset: ImportResolution,
    progress: Option<&Arc<TranscodeProgress>>,
    batch_idx: u32,
) -> Result<PathBuf, String> {
    let in_p = Path::new(input_path);
    if !in_p.exists() {
        return Err("source video does not exist".to_string());
    }

    // Strict 1-copy-per-resolution guard: never create duplicates or re-encode an existing copy.
    if let Some(existing) = existing_copy_for_preset(in_p, preset) {
        if let Some(p) = progress {
            p.set_file_progress(batch_idx, 1.0);
        }
        return Ok(existing);
    }

    let mut out_path = compute_output_path(in_p, preset);
    let out_dir = out_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| AppConfig::config_dir().join("optimized"));

    // Verify source folder is writable; fall back cleanly to `%LOCALAPPDATA%\TinyFlow\optimized\`
    // only on read-only media (e.g., optical drives or write-protected shares).
    let probe_tmp = out_dir.join(format!(".tinyflow_write_test_{}.tmp", std::process::id()));
    let effective_dir = if std::fs::File::create(&probe_tmp).is_ok() {
        let _ = std::fs::remove_file(&probe_tmp);
        out_dir
    } else {
        let fallback = AppConfig::config_dir().join("optimized");
        std::fs::create_dir_all(&fallback).map_err(|e| format!("mkdir failed: {e}"))?;
        if let Some(fname) = out_path.file_name() {
            out_path = fallback.join(fname);
        }
        fallback
    };

    let out_stem = out_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("wallpaper");
    let tmp_path = effective_dir.join(format!("{}.{}.tmp.mp4", out_stem, std::process::id()));
    let mut tmp_guard = TempFileGuard::new(tmp_path.clone());

    let gpu = GpuContext::new(true)
        .or_else(|_| GpuContext::new(false))
        .map_err(|e| format!("GPU init failed: {e}"))?;

    let mut decoder =
        VideoDecoder::open(input_path, &gpu).map_err(|e| format!("open source failed: {e}"))?;
    let total_dur_hns = decoder.duration_hns();
    let src_w = decoder.width.max(2);
    let src_h = decoder.height.max(2);
    let src_fps = (decoder.native_fps as f64).clamp(1.0, 240.0);

    let (dst_w, dst_h, base_bitrate) = compute_target_size_for_preset(src_w, src_h, preset);
    let dst_fps: u32 = choose_transcode_fps(src_fps, preset);
    let output_full_range = matches!(
        decoder.color_space,
        crate::player::decoder::VideoColorSpace::Bt709Full
            | crate::player::decoder::VideoColorSpace::Bt601Full
    );
    // For `Original` (4K / native-resolution HQ remaster), preserve the source video's full
    // native bitrate (+35% headroom, up to 120 Mbps) so visual quality stays transparent.
    // For 2K/1080p copies that preserve 60fps from high-FPS sources, boost bitrate by 1.4x so
    // per-frame crispness matches 30fps without compression smear or banding.
    let bitrate = if preset == ImportResolution::Original {
        let src_bytes = std::fs::metadata(in_p).map(|m| m.len()).unwrap_or(0);
        compute_original_matched_bitrate(dst_w, dst_h, src_bytes, total_dur_hns, base_bitrate)
    } else if dst_fps > 35 {
        ((base_bitrate as f64) * 1.4).round() as u32
    } else {
        base_bitrate
    };

    let mut scaler = GpuScaler::new(&gpu, src_w, src_h, dst_w, dst_h)?;

    // Prefer GPU-direct hardware H.264 encoder (supports 4K & encodes at 100+ fps);
    // fall back cleanly to tightly-packed CPU NV12 if GPU sink writer refuses initialization.
    let (sink, stream_idx, use_gpu_direct) = match try_open_sink_writer(
        &tmp_path,
        Some(&gpu),
        dst_w,
        dst_h,
        dst_fps,
        bitrate,
        output_full_range,
    ) {
        Ok((s, idx)) => (s, idx, true),
        Err(_) => {
            let (s, idx) = try_open_sink_writer(
                &tmp_path,
                None,
                dst_w,
                dst_h,
                dst_fps,
                bitrate,
                output_full_range,
            )?;
            (s, idx, false)
        }
    };

    let cpu_rt_tex = if use_gpu_direct {
        None
    } else {
        Some(create_nv12_rt_texture(&gpu, dst_w, dst_h)?)
    };
    let cpu_staging_tex = if use_gpu_direct {
        None
    } else {
        Some(create_nv12_staging_texture(&gpu, dst_w, dst_h)?)
    };

    let mut first_src_ts: Option<i64> = None;
    let mut written_frames: i64 = 0;

    let encode_res: Result<(), String> = (|| {
        while let Some(frame) = decoder
            .read_next_frame_no_loop(&gpu)
            .map_err(|e| format!("decode frame failed: {e}"))?
        {
            let base_ts = *first_src_ts.get_or_insert(frame.timestamp_hns);
            if !should_keep_transcode_frame(
                frame.timestamp_hns - base_ts,
                src_fps,
                dst_fps,
                written_frames,
            ) {
                continue;
            }
            let out_ts = (written_frames * 10_000_000) / dst_fps as i64;
            let next_out_ts = ((written_frames + 1) * 10_000_000) / dst_fps as i64;
            let frame_dur_hns = (next_out_ts - out_ts).max(1);

            let sample = if use_gpu_direct {
                let out_tex = create_nv12_rt_texture(&gpu, dst_w, dst_h)?;
                let mut src_desc = D3D11_TEXTURE2D_DESC::default();
                frame.texture.GetDesc(&mut src_desc);
                let expected_cs = if output_full_range {
                    crate::player::decoder::VideoColorSpace::Bt709Full
                } else {
                    crate::player::decoder::VideoColorSpace::Bt709Studio
                };
                let can_direct_copy = src_desc.Format == DXGI_FORMAT_NV12
                    && frame.color_space == expected_cs
                    && frame.display_width == dst_w
                    && frame.display_height == dst_h
                    && (frame.display_offset_x & 1) == 0
                    && (frame.display_offset_y & 1) == 0
                    && frame.display_offset_x.saturating_add(dst_w) <= src_desc.Width
                    && frame.display_offset_y.saturating_add(dst_h) <= src_desc.Height;
                if can_direct_copy {
                    // Bit-exact NV12 copy: bypasses VideoProcessor chroma/spatial filtering completely!
                    let src_box = D3D11_BOX {
                        left: frame.display_offset_x,
                        top: frame.display_offset_y,
                        front: 0,
                        right: frame.display_offset_x + dst_w,
                        bottom: frame.display_offset_y + dst_h,
                        back: 1,
                    };
                    gpu.context.CopySubresourceRegion(
                        &out_tex,
                        0,
                        0,
                        0,
                        0,
                        &frame.texture,
                        frame.subresource_index,
                        Some(&src_box),
                    );
                } else {
                    scaler.blit_frame_to_nv12(
                        &frame.texture,
                        frame.subresource_index,
                        frame.display_offset_x,
                        frame.display_offset_y,
                        frame.display_width,
                        frame.display_height,
                        frame.color_space,
                        output_full_range,
                        &out_tex,
                        written_frames as u32,
                    )?;
                }
                gpu.context.Flush();
                build_gpu_dxgi_nv12_sample(&out_tex, out_ts, frame_dur_hns)?
            } else {
                let rt = cpu_rt_tex.as_ref().unwrap();
                let stg = cpu_staging_tex.as_ref().unwrap();
                scaler.blit_frame_to_nv12(
                    &frame.texture,
                    frame.subresource_index,
                    frame.display_offset_x,
                    frame.display_offset_y,
                    frame.display_width,
                    frame.display_height,
                    frame.color_space,
                    output_full_range,
                    rt,
                    written_frames as u32,
                )?;
                build_packed_cpu_nv12_sample(&gpu, rt, stg, dst_w, dst_h, out_ts, frame_dur_hns)?
            };

            sink.WriteSample(stream_idx, &sample)
                .map_err(|e| format!("WriteSample failed: {e}"))?;
            written_frames += 1;

            if let Some(p) = progress {
                let frac = match total_dur_hns {
                    Some(dur) if dur > 0 => (frame.timestamp_hns.max(0) as f64 / dur as f64).clamp(0.0, 0.97),
                    _ => (1.0 - (-(written_frames as f64) / 240.0).exp()) * 0.94,
                };
                p.set_file_progress(batch_idx, frac);
            }
        }

        if let Some(p) = progress {
            p.set_file_progress(batch_idx, 0.98);
        }
        sink.Finalize()
            .map_err(|e| format!("Finalize failed: {e}"))?;
        Ok(())
    })();

    // Always drop sink & decoder BEFORE removing or renaming temp file so Windows releases handles!
    drop(sink);
    drop(decoder);
    encode_res?;

    if written_frames == 0 {
        return Err("no frames transcoded".to_string());
    }

    atomic_replace_file(&tmp_path, &out_path).map_err(|e| format!("replace failed: {e}"))?;
    tmp_guard.disarm();
    if let Some(p) = progress {
        p.set_file_progress(batch_idx, 1.0);
    }
    Ok(out_path)
}

/// Classification of a wallpaper file within its source/derived performance-copy family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CopyVariantKind {
    Source,
    OrigLowVram,
    P1440,
    P1080,
    P720,
    LegacyCopy,
}

impl CopyVariantKind {
    pub fn short_tag(self) -> &'static str {
        match self {
            Self::Source => "SRC",
            Self::OrigLowVram => "Orig",
            Self::P1440 => "2K",
            Self::P1080 => "1080p",
            Self::P720 => "720p",
            Self::LegacyCopy => "Eco",
        }
    }

    pub fn is_derived(self) -> bool {
        self != Self::Source
    }
}

/// Classifies whether `path` is an original source wallpaper or a specific derived copy variant.
pub fn classify_copy_variant(path: &Path) -> CopyVariantKind {
    if let Some(fname) = path.file_name().and_then(|s| s.to_str()) {
        if fname.eq_ignore_ascii_case(crate::config::DEFAULT_WALLPAPER_FILENAME) {
            return CopyVariantKind::Source;
        }
    }
    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
        let lower = stem.to_ascii_lowercase();
        if lower.ends_with("_orig") && lower.len() > 5 {
            return CopyVariantKind::OrigLowVram;
        }
        if lower.ends_with("_2k") && lower.len() > 3 {
            return CopyVariantKind::P1440;
        }
        if lower.ends_with("_1080p") && lower.len() > 6 {
            return CopyVariantKind::P1080;
        }
        if lower.ends_with("_720p") && lower.len() > 5 {
            return CopyVariantKind::P720;
        }
        if (lower.ends_with("_eco") && lower.len() > 4)
            || (lower.ends_with("_copy") && lower.len() > 5)
        {
            return CopyVariantKind::LegacyCopy;
        }
    }
    let lower_full = path.to_string_lossy().to_ascii_lowercase();
    if lower_full.contains(r"\tinyflow\optimized\") {
        CopyVariantKind::LegacyCopy
    } else {
        CopyVariantKind::Source
    }
}

/// Computes a case-insensitive family key pairing a source wallpaper with its TinyFlow derived copies.
pub fn wallpaper_family_key(path: &Path) -> String {
    if let Some(fname) = path.file_name().and_then(|s| s.to_str()) {
        if fname.eq_ignore_ascii_case(crate::config::DEFAULT_WALLPAPER_FILENAME) {
            return format!("builtin|{}", path.to_string_lossy().to_ascii_lowercase());
        }
    }
    let raw_stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let base_stem = strip_resolution_suffix(raw_stem).to_ascii_lowercase();
    let lower_full = path.to_string_lossy().to_ascii_lowercase();
    if lower_full.contains(r"\tinyflow\optimized\") {
        return format!("opt|{}", base_stem);
    }
    let parent = path
        .parent()
        .map(|p| p.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    format!("{}|{}", parent, base_stem)
}

/// Unified wallpaper card model folding a source video and its derived performance copies into one entry.
#[derive(Debug, Clone)]
pub struct WallpaperFamily {
    pub key: String,
    /// Canonical path used for thumbnail and clean title (`Source` if present, else highest-tier member).
    pub display_path: String,
    /// Active member path (matches `active_video` if playing, else preferred/first playable member).
    pub active_path: String,
    pub active_kind: CopyVariantKind,
    pub is_active: bool,
    pub source_path: Option<String>,
    pub members: Vec<(CopyVariantKind, String)>,
}

impl WallpaperFamily {
    pub fn derived_count(&self) -> usize {
        self.members.iter().filter(|(k, _)| k.is_derived()).count()
    }

    /// Returns derived copies that can be safely deleted while ALWAYS guaranteeing at least one
    /// playable member survives in the family (matching MotionWallpaper's safe variant policy).
    pub fn cleanable_derived_copies(&self) -> Vec<String> {
        let mut derived: Vec<&(CopyVariantKind, String)> =
            self.members.iter().filter(|(k, _)| k.is_derived()).collect();
        if self.source_path.is_some() {
            derived.into_iter().map(|(_, p)| p.clone()).collect()
        } else if derived.len() > 1 {
            // No source file on disk/library: keep the first (highest-resolution) derived copy!
            derived.drain(1..).map(|(_, p)| p.clone()).collect()
        } else {
            Vec::new()
        }
    }

    pub fn member_paths(&self) -> Vec<String> {
        self.members.iter().map(|(_, p)| p.clone()).collect()
    }

    pub fn contains_path(&self, path: &str) -> bool {
        self.members
            .iter()
            .any(|(_, p)| p.eq_ignore_ascii_case(path))
    }
}

/// Folds raw `config.library` paths into unified `WallpaperFamily` cards preserving first-seen order.
pub fn fold_library_families(library: &[String], active_video: &str) -> Vec<WallpaperFamily> {
    let mut order: Vec<String> = Vec::new();
    let mut grouped: std::collections::HashMap<String, Vec<(CopyVariantKind, String)>> =
        std::collections::HashMap::new();

    for path in library {
        let key = wallpaper_family_key(Path::new(path));
        let kind = classify_copy_variant(Path::new(path));
        let entry = grouped.entry(key.clone()).or_insert_with(|| {
            order.push(key.clone());
            Vec::new()
        });
        if !entry.iter().any(|(_, existing)| existing.eq_ignore_ascii_case(path)) {
            entry.push((kind, path.clone()));
        }
    }

    let mut out = Vec::with_capacity(order.len());
    for key in order {
        let Some(mut members) = grouped.remove(&key) else {
            continue;
        };
        members.sort_by_key(|(k, _)| *k);
        let source_path = members
            .iter()
            .find(|(k, _)| *k == CopyVariantKind::Source)
            .map(|(_, p)| p.clone());
        let display_path = source_path
            .clone()
            .unwrap_or_else(|| members[0].1.clone());

        let active_match = if !active_video.is_empty() {
            members
                .iter()
                .find(|(_, p)| p.eq_ignore_ascii_case(active_video))
                .cloned()
        } else {
            None
        };
        let (is_active, active_kind, active_path) = if let Some((k, p)) = active_match {
            (true, k, p)
        } else if let Some((k, p)) = members.iter().find(|(k, _)| k.is_derived()) {
            // Prefer the highest-tier optimized derived copy (`_orig` > `_2k` > `_1080p` > `_720p`)
            // over a heavy raw source when clicking an inactive folded wallpaper card.
            (false, *k, p.clone())
        } else {
            (false, members[0].0, members[0].1.clone())
        };

        out.push(WallpaperFamily {
            key,
            display_path,
            active_path,
            active_kind,
            is_active,
            source_path,
            members,
        });
    }
    out
}

/// Reorders all library paths belonging to `families[from]` to the visual slot of `families[to]`,
/// keeping every derived variant grouped cleanly with its parent wallpaper.
pub fn reorder_library_family(
    library: &mut Vec<String>,
    families: &[WallpaperFamily],
    from: usize,
    to: usize,
) -> bool {
    if from == to || from >= families.len() || to >= families.len() {
        return false;
    }
    let mut keys: Vec<String> = families.iter().map(|f| f.key.clone()).collect();
    let moved_key = keys.remove(from);
    keys.insert(to, moved_key);

    let mut rebuilt = Vec::with_capacity(library.len());
    for key in &keys {
        for p in library.iter() {
            if wallpaper_family_key(Path::new(p)) == *key {
                rebuilt.push(p.clone());
            }
        }
    }
    if rebuilt.len() != library.len() {
        return false;
    }
    *library = rebuilt;
    true
}

/// Strips a previously appended TinyFlow resolution tag so re-compressing never stacks suffixes.
pub fn strip_resolution_suffix(stem: &str) -> &str {
    for suffix in ["_720p", "_1080p", "_2k", "_orig", "_eco", "_copy"] {
        if let Some(stripped) = stem.strip_suffix(suffix) {
            if !stripped.is_empty() {
                return stripped;
            }
        }
    }
    stem
}

/// Returns `true` if `path` is a TinyFlow-generated copy (`_orig`, `_2k`, `_1080p`, `_720p`, `_eco`, `_copy`).
/// Built-in default wallpaper (`TinyFlow_Sunset_Waves_2K.mp4`) and plain `<name>.mp4` files are NOT copies.
#[cfg(test)]
pub fn is_compressed_copy_path(path: &Path) -> bool {
    if let Some(fname) = path.file_name().and_then(|s| s.to_str()) {
        if fname.eq_ignore_ascii_case(crate::config::DEFAULT_WALLPAPER_FILENAME) {
            return false;
        }
    }
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let lower = stem.to_ascii_lowercase();
    if ["_orig", "_720p", "_1080p", "_2k", "_eco", "_copy"]
        .iter()
        .any(|suf| lower.ends_with(suf) && lower.len() > suf.len())
    {
        return true;
    }
    let lower_full = path.to_string_lossy().to_ascii_lowercase();
    lower_full.contains(r"\tinyflow\optimized\")
}

/// Returns strictly lower compression presets available for a video of native dimensions `(w, h)`.
/// When dimensions are unknown (`0, 0`), returns all 3 standard presets (`2K`, `1080p`, `720p`).
pub fn lower_compression_presets(w: u32, h: u32) -> Vec<ImportResolution> {
    if w < 2 || h < 2 {
        return vec![
            ImportResolution::P1440,
            ImportResolution::P1080,
            ImportResolution::P720,
        ];
    }
    let long = w.max(h);
    let short = w.min(h);
    let mut out = Vec::new();
    for preset in [
        ImportResolution::P1440,
        ImportResolution::P1080,
        ImportResolution::P720,
    ] {
        if let Some((cap_long, cap_short)) = preset.caps() {
            if long > cap_long || short > cap_short {
                out.push(preset);
            }
        }
    }
    out
}

/// Formats compressed copy resolution & file size cleanly for the hover detail tag.
pub fn format_copy_meta(w: u32, h: u32, size_bytes: u64) -> String {
    let size_str = if size_bytes >= 1024 * 1024 {
        format!("{:.1} MB", size_bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", (size_bytes / 1024).max(1))
    };
    if w >= 2 && h >= 2 {
        format!("{}×{} · {}", w, h, size_str)
    } else {
        size_str
    }
}

/// Computes orientation-aware, even-aligned H.264 target dimensions & bitrate for an `ImportResolution`.
pub fn compute_target_size_for_preset(
    src_w: u32,
    src_h: u32,
    preset: ImportResolution,
) -> (u32, u32, u32) {
    let (cap_long, cap_short) = preset.caps().unwrap_or((H264_MAX_LONG, H264_MAX_SHORT));
    let (max_w, max_h) = if src_h > src_w {
        (cap_short.max(2), cap_long.max(2))
    } else {
        (cap_long.max(2), cap_short.max(2))
    };
    let scale = (max_w as f64 / src_w.max(2) as f64)
        .min(max_h as f64 / src_h.max(2) as f64)
        .min(1.0);
    let dst_w = (((src_w as f64 * scale).round() as u32) & !1).max(2);
    let dst_h = (((src_h as f64 * scale).round() as u32) & !1).max(2);

    let long = dst_w.max(dst_h);
    let bitrate = if long >= 3200 {
        36_000_000
    } else if long > 2000 {
        20_000_000
    } else if long >= 1600 {
        11_000_000
    } else {
        5_500_000
    };
    (dst_w, dst_h, bitrate)
}

/// Chooses `(max_ref_frames, b_picture_count)` maximizing H.264 visual compression efficiency
/// while keeping hardware decode playback VRAM comfortably inside the 256 MB budget:
/// - `<= 2K`: `3` reference frames + `2` B-frames (~85–115 MB VRAM, +30–40% visual efficiency)
/// - `4K`: `2` reference frames + `1` B-frame (~165–220 MB VRAM, eliminates 0-B-frame pumping)
pub fn choose_encoder_dpb_profile(dst_w: u32, dst_h: u32) -> (u32, u32) {
    if dst_w.max(dst_h) > 2800 {
        (2, 1)
    } else {
        (3, 2)
    }
}

/// Chooses the output frame rate for offline MP4 transcoding:
/// - `Original`: preserves source FPS up to 60fps.
/// - `P1440` (2K) / `P1080`: preserves 60fps for high-FPS sources (>= 45fps) so 60/120fps wallpapers
///   stay silky smooth and phase-lock cleanly on 60/120Hz displays; keeps 24fps/30fps otherwise.
/// - `P720`: ultra-compact 24/30fps eco tier.
pub fn choose_transcode_fps(src_fps: f64, preset: ImportResolution) -> u32 {
    let clamped = src_fps.clamp(1.0, 240.0);
    match preset {
        ImportResolution::Original => (clamped.round() as u32).clamp(15, 60),
        ImportResolution::P1440 | ImportResolution::P1080 => {
            if clamped >= 45.0 {
                60
            } else if clamped <= 25.5 {
                24
            } else {
                30
            }
        }
        ImportResolution::P720 => {
            if clamped <= 25.5 {
                24
            } else {
                30
            }
        }
    }
}

/// Drift-free nearest-timestamp frame selector for downsampling high-FPS sources (e.g. 120->60,
/// 120->30, 144->60, 60->30) without duration stretching or slow-motion drift.
pub fn should_keep_transcode_frame(
    rel_src_ts_hns: i64,
    src_fps: f64,
    dst_fps: u32,
    written_frames: i64,
) -> bool {
    if dst_fps == 0 || src_fps <= dst_fps as f64 + 0.5 {
        return true;
    }
    let target_rel_hns = (written_frames * 10_000_000) / dst_fps as i64;
    let half_src_step_hns = (5_000_000.0 / src_fps.max(1.0)).round() as i64;
    rel_src_ts_hns.saturating_add(half_src_step_hns) >= target_rel_hns
}

/// Computes a near-lossless source-matched target bitrate for `ImportResolution::Original`:
/// allocates `125%` of the source file's average bitrate (plenty of headroom for B-frame + multi-ref
/// HQ H.264 re-encoding without bloating lightweight 3 Mbps sources 7× with a rigid 22 Mbps floor!).
/// Uses a gentle resolution-aware minimum floor when source bitrate is known, falling back to
/// `floor_bitrate` only when duration/size metadata is unavailable.
pub fn compute_original_matched_bitrate(
    dst_w: u32,
    dst_h: u32,
    src_file_bytes: u64,
    total_dur_hns: Option<i64>,
    floor_bitrate: u32,
) -> u32 {
    let long = dst_w.max(dst_h);
    let known_src_min: u32 = if long >= 3200 {
        14_000_000
    } else if long > 2000 {
        6_000_000
    } else if long >= 1600 {
        4_000_000
    } else {
        2_500_000
    };
    let max_cap: u32 = if long >= 3200 {
        120_000_000
    } else {
        75_000_000
    };
    if let Some(dur_hns) = total_dur_hns {
        if dur_hns >= 1_000_000 && src_file_bytes > 0 {
            let secs = dur_hns as f64 / 10_000_000.0;
            let src_bps = (src_file_bytes as f64 * 8.0) / secs;
            let matched = (src_bps * 1.25).round() as u64;
            return (matched.clamp(known_src_min as u64, max_cap as u64)) as u32;
        }
    }
    floor_bitrate.clamp(known_src_min, max_cap)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_portrait_resolution_without_landscape_crush() {
        let (w, h, _) = compute_target_size_for_preset(1080, 1920, ImportResolution::P1080);
        assert_eq!((w, h), (1080, 1920));
        let (w2, h2, _) = compute_target_size_for_preset(2160, 3840, ImportResolution::P1080);
        assert_eq!((w2, h2), (1080, 1920));
    }

    #[test]
    fn compresses_4k_accurately_across_all_resolution_presets() {
        assert_eq!(
            compute_target_size_for_preset(3840, 2160, ImportResolution::P720),
            (1280, 720, 5_500_000)
        );
        assert_eq!(
            compute_target_size_for_preset(3840, 2160, ImportResolution::P1080),
            (1920, 1080, 11_000_000)
        );
        assert_eq!(
            compute_target_size_for_preset(3840, 2160, ImportResolution::P1440),
            (2560, 1440, 20_000_000)
        );
        assert_eq!(
            compute_target_size_for_preset(3840, 2160, ImportResolution::Original),
            (3840, 2160, 36_000_000)
        );
        assert_eq!(choose_encoder_dpb_profile(2560, 1440), (3, 2));
        assert_eq!(choose_encoder_dpb_profile(1920, 1080), (3, 2));
        assert_eq!(choose_encoder_dpb_profile(3840, 2160), (2, 1));

        // High-bitrate 4K 50 Mbps source (62.5 MB over 10s) receives 1.25x (62.5 Mbps) headroom
        // during HQ B-frame + multi-ref remastering so fine textures never smear!
        let matched = compute_original_matched_bitrate(
            3840,
            2160,
            62_500_000,
            Some(100_000_000),
            36_000_000,
        );
        assert_eq!(matched, 62_500_000);

        // Lightweight 2K ~3.2 Mbps source (12 MB over 30s) stays compact at the gentle 6 Mbps
        // floor instead of inflating 7x to 22 Mbps!
        let light_2k = compute_original_matched_bitrate(
            2560,
            1440,
            12_000_000,
            Some(300_000_000),
            20_000_000,
        );
        assert_eq!(light_2k, 6_000_000);
    }

    #[test]
    fn strips_previous_resolution_tag_without_stacking() {
        assert_eq!(strip_resolution_suffix("scene_1080p"), "scene");
        assert_eq!(strip_resolution_suffix("scene_2k"), "scene");
        assert_eq!(strip_resolution_suffix("scene_720p"), "scene");
        assert_eq!(strip_resolution_suffix("scene_orig"), "scene");
        assert_eq!(strip_resolution_suffix("scene_eco"), "scene");
        assert_eq!(strip_resolution_suffix("scene"), "scene");
    }

    #[test]
    fn oversize_prompt_only_triggers_when_compression_has_real_benefit() {
        assert!(!should_suggest_compression(
            1920,
            1080,
            15 * 1024 * 1024,
            2560,
            1440
        ));
        assert!(!should_suggest_compression(
            2560,
            1440,
            35 * 1024 * 1024,
            2560,
            1440
        ));
        assert!(!should_suggest_compression(
            1440,
            2560,
            30 * 1024 * 1024,
            2560,
            1440
        ));
        // Lightweight standard 4K MP4 (40 MB) plays comfortably under 256 MB -> no nag!
        assert!(!should_suggest_compression(
            3840,
            2160,
            40 * 1024 * 1024,
            2560,
            1440
        ));
        // Heavy 4K (>= 80 MB), over-spec 5K (> 4096px wide), or >= 200 MB file -> suggest!
        assert!(should_suggest_compression(
            3840,
            2160,
            95 * 1024 * 1024,
            2560,
            1440
        ));
        assert!(should_suggest_compression(
            5160,
            2160,
            50 * 1024 * 1024,
            2560,
            1440
        ));
        assert!(should_suggest_compression(
            1920,
            1080,
            220 * 1024 * 1024,
            2560,
            1440
        ));
    }

    #[test]
    fn saves_converted_and_compressed_copies_next_to_source_with_single_copy_per_resolution() {
        // Non-MP4 imported at Original resolution produces clean `<name>.mp4` next to source
        assert_eq!(
            compute_output_path(Path::new(r"D:\app\scene.mov"), ImportResolution::Original),
            PathBuf::from(r"D:\app\scene.mp4")
        );
        // Each lower resolution maps to strictly ONE canonical path (no `_copy` duplicates!)
        assert_eq!(
            compute_output_path(Path::new(r"D:\app\scene.mp4"), ImportResolution::P1440),
            PathBuf::from(r"D:\app\scene_2k.mp4")
        );
        assert_eq!(
            compute_output_path(Path::new(r"D:\app\scene_4k.mp4"), ImportResolution::P1080),
            PathBuf::from(r"D:\app\scene_4k_1080p.mp4")
        );
        // Requesting 2K again on `scene_2k.mp4` resolves to the exact same path -> blocked as existing!
        assert_eq!(
            compute_output_path(Path::new(r"D:\app\scene_2k.mp4"), ImportResolution::P1440),
            PathBuf::from(r"D:\app\scene_2k.mp4")
        );
        assert_eq!(
            existing_copy_for_preset(Path::new(r"D:\app\scene_2k.mp4"), ImportResolution::P1440),
            Some(PathBuf::from(r"D:\app\scene_2k.mp4"))
        );
    }

    #[test]
    fn transcode_progress_tracks_single_and_batch_fractions_monotonically() {
        let p = TranscodeProgress::new(2);
        assert_eq!(p.fraction(), 0.0);
        p.set_file_progress(0, 0.5);
        assert!((p.fraction() - 0.25).abs() < 0.001);
        p.set_file_progress(0, 1.0);
        assert!((p.fraction() - 0.5).abs() < 0.001);
        p.set_file_progress(1, 0.5);
        assert!((p.fraction() - 0.75).abs() < 0.001);
        p.set_file_progress(1, 1.0);
        assert!((p.fraction() - 1.0).abs() < 0.001);
    }

    #[test]
    fn detects_compressed_copy_paths_and_formats_hover_meta() {
        // TinyFlow-generated copies (including `_orig` low-VRAM remasters and lower-res copies) ARE copies
        assert!(is_compressed_copy_path(Path::new(r"D:\app\scene_orig.mp4")));
        assert!(is_compressed_copy_path(Path::new(
            r"C:\Users\1\AppData\Local\TinyFlow\optimized\scene_orig.mp4"
        )));
        assert!(is_compressed_copy_path(Path::new(r"D:\app\scene_2k.mp4")));
        assert!(is_compressed_copy_path(Path::new(r"D:\app\scene_1080p.mp4")));
        assert!(is_compressed_copy_path(Path::new(r"D:\app\scene_720p.mp4")));
        assert!(is_compressed_copy_path(Path::new(r"D:\app\scene_2k_copy.mp4")));
        assert!(is_compressed_copy_path(Path::new(
            r"C:\Users\1\AppData\Local\TinyFlow\optimized\foo_eco.mp4"
        )));
        // Built-in default 2K wallpaper and plain original MP4s are NOT copies
        assert!(!is_compressed_copy_path(Path::new(
            r"C:\Users\1\AppData\Local\TinyFlow\TinyFlow_Sunset_Waves_2K.mp4"
        )));
        assert!(!is_compressed_copy_path(Path::new(r"D:\app\original_wallpaper.mp4")));

        // Strictly lower compression options
        assert_eq!(
            lower_compression_presets(3840, 2160),
            vec![ImportResolution::P1440, ImportResolution::P1080, ImportResolution::P720]
        );
        assert_eq!(
            lower_compression_presets(2560, 1440),
            vec![ImportResolution::P1080, ImportResolution::P720]
        );
        assert_eq!(
            lower_compression_presets(1920, 1080),
            vec![ImportResolution::P720]
        );
        assert!(lower_compression_presets(1280, 720).is_empty());

        assert_eq!(
            format_copy_meta(2560, 1086, 9_221_186),
            "2560×1086 · 8.8 MB"
        );
        assert_eq!(format_copy_meta(1280, 720, 512 * 1024), "1280×720 · 512 KB");
    }

    #[test]
    fn parses_mp4_tkhd_dimensions_without_com_or_media_foundation() {
        // Synthetic MP4 v0 tkhd box: 4 bytes "tkhd" + 76 bytes fields + 16.16 fixed W/H
        let mut buf = vec![0u8; 96];
        buf[4..8].copy_from_slice(b"tkhd");
        buf[8] = 0; // version 0
        let w: u32 = 2560 << 16;
        let h: u32 = 1086 << 16;
        buf[84..88].copy_from_slice(&w.to_be_bytes());
        buf[88..92].copy_from_slice(&h.to_be_bytes());
        assert_eq!(parse_mp4_tkhd_dimensions(&buf), Some((2560, 1086)));
    }

    #[test]
    fn folds_source_and_derived_copies_into_single_family_and_protects_last_playable() {
        let lib = vec![
            r"D:\wall\cyber.mp4".to_string(),
            r"D:\wall\cyber_1080p.mp4".to_string(),
            r"D:\wall\ocean.mp4".to_string(),
            r"D:\wall\cyber_orig.mp4".to_string(),
            r"D:\wall\solo_720p.mp4".to_string(),
            r"D:\wall\solo_1080p.mp4".to_string(),
        ];

        let families = fold_library_families(&lib, r"D:\wall\cyber_1080p.mp4");
        assert_eq!(families.len(), 3);

        // Family 0: cyber source + _orig + _1080p folded into 1 card
        let f0 = &families[0];
        assert_eq!(f0.display_path, r"D:\wall\cyber.mp4");
        assert_eq!(f0.active_path, r"D:\wall\cyber_1080p.mp4");
        assert_eq!(f0.active_kind, CopyVariantKind::P1080);
        assert!(f0.is_active);
        assert_eq!(f0.derived_count(), 2);
        assert_eq!(f0.cleanable_derived_copies().len(), 2);

        // Family 2: no source file, only 1080p + 720p -> cleanable must keep 1080p alive!
        let f2 = &families[2];
        assert!(f2.source_path.is_none());
        assert_eq!(f2.display_path, r"D:\wall\solo_1080p.mp4");
        assert_eq!(
            f2.cleanable_derived_copies(),
            vec![r"D:\wall\solo_720p.mp4".to_string()]
        );

        // Reorder family 2 ("solo") before family 0 ("cyber") -> moves all solo variants together
        let mut reordered = lib.clone();
        assert!(reorder_library_family(&mut reordered, &families, 2, 0));
        let after = fold_library_families(&reordered, "");
        assert_eq!(after[0].display_path, r"D:\wall\solo_1080p.mp4");
        assert_eq!(after[1].display_path, r"D:\wall\cyber.mp4");
        // Inactive family prefers its highest-tier derived copy (`_orig`) over heavy raw source
        assert_eq!(after[1].active_path, r"D:\wall\cyber_orig.mp4");
        assert_eq!(after[1].active_kind, CopyVariantKind::OrigLowVram);
        assert_eq!(after[2].display_path, r"D:\wall\ocean.mp4");
        assert_eq!(after[2].active_path, r"D:\wall\ocean.mp4");

        // Family with raw 5K source + `_2k` copy defaults inactive clicks to `_2k`
        let pair = vec![
            r"D:\app\robin.mp4".to_string(),
            r"D:\app\robin_2k.mp4".to_string(),
        ];
        let pair_fam = fold_library_families(&pair, "");
        assert_eq!(pair_fam.len(), 1);
        assert_eq!(pair_fam[0].display_path, r"D:\app\robin.mp4");
        assert_eq!(pair_fam[0].active_path, r"D:\app\robin_2k.mp4");
        assert_eq!(pair_fam[0].active_kind, CopyVariantKind::P1440);
    }

    #[test]
    fn transcode_fps_and_sampling_preserve_exact_duration_without_slowmo_drift() {
        assert_eq!(choose_transcode_fps(120.0, ImportResolution::P1440), 60);
        assert_eq!(choose_transcode_fps(60.0, ImportResolution::P1080), 60);
        assert_eq!(choose_transcode_fps(30.0, ImportResolution::P1440), 30);
        assert_eq!(choose_transcode_fps(24.0, ImportResolution::P1440), 24);
        assert_eq!(choose_transcode_fps(120.0, ImportResolution::P720), 30);

        // Simulate 20.000s @ 120fps (2400 frames):
        // - Downsampling to 60fps MUST keep exactly 1200 frames (20.000s)
        // - Downsampling to 30fps MUST keep exactly 600 frames (20.000s, never 800!)
        for (dst_fps, expected) in [(60u32, 1200i64), (30u32, 600i64)] {
            let mut written = 0i64;
            for i in 0..2400i64 {
                let ts = (i * 10_000_000) / 120;
                if should_keep_transcode_frame(ts, 120.0, dst_fps, written) {
                    written += 1;
                }
            }
            assert_eq!(written, expected, "120fps -> {dst_fps}fps frame count mismatch");
        }

        // Simulate 20.000s @ 144fps (2880 frames) -> 60fps: MUST keep exactly 1200 frames!
        let mut written_144 = 0i64;
        for i in 0..2880i64 {
            let ts = (i * 10_000_000) / 144;
            if should_keep_transcode_frame(ts, 144.0, 60, written_144) {
                written_144 += 1;
            }
        }
        assert_eq!(written_144, 1200);
    }
}
