use std::path::{Path, PathBuf};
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
    MFCreateSinkWriterFromURL, MFMediaType_Video,
    MFNominalRange_0_255, MFNominalRange_16_235, MFShutdown, MFStartup, MFVideoFormat_H264,
    MFVideoFormat_NV12, MFVideoPrimaries_BT709, MFVideoTransFunc_709, MFSTARTUP_LITE,
    MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO,
    MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES,
    MF_MT_YUV_MATRIX, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SINK_WRITER_D3D_MANAGER,
    MF_SINK_WRITER_DISABLE_THROTTLING, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use crate::config::{atomic_replace_file, is_mp4_file, AppConfig, ImportResolution};
use crate::player::decoder::VideoDecoder;
use crate::player::gpu::GpuContext;

use super::family::{compute_output_path, existing_copy_for_preset};
use super::plan::{
    choose_encoder_dpb_profile, choose_transcode_fps, compute_target_size_for_preset,
    compute_transcode_crop_rect, resolve_downward_bitrate, should_keep_transcode_frame,
    TranscodeOptions, TranscodeProgress,
};

/// H.264 High profile (`eAVEncH264VProfile_High`), required by MF H.264 encoders for 2K/4K.
const H264_PROFILE_HIGH: u32 = 100;
/// `MFVideoTransferMatrix_BT709` = 1.
const YUV_MATRIX_BT709: u32 = 1;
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


/// Zero-dependency GPU-accelerated Windows Media Foundation offline H.264 MP4 converter &
/// resolution compressor:
/// 1. Decodes via `VideoDecoder` (D3D11VA NV12 / 10-bit P010 HEVC/H.264/AV1/VP9, zero audio).
/// 2. Optionally crops to the user's Cover-mode monitor viewport, then scales & color-normalizes
///    on GPU via `ID3D11VideoProcessor` into exact `(dst_w, dst_h)` 8-bit NV12 BT.709.
/// 3. Encodes via `IMFSinkWriter` (GPU Direct DXGI surface first, tightly-packed CPU NV12 fallback)
///    with strictly downward-only bitrate capping + anti-bloat file-size guard.
pub fn transcode_to_mp4(input_path: &str, preset: ImportResolution) -> Result<PathBuf, String> {
    transcode_to_mp4_with_options(input_path, preset, TranscodeOptions::default(), None, 0)
}

/// Same as `transcode_to_mp4`, streaming real frame-by-frame progress into `progress`.
#[allow(dead_code)]
pub fn transcode_to_mp4_with_progress(
    input_path: &str,
    preset: ImportResolution,
    progress: Option<&Arc<TranscodeProgress>>,
    batch_idx: u32,
) -> Result<PathBuf, String> {
    transcode_to_mp4_with_options(input_path, preset, TranscodeOptions::default(), progress, batch_idx)
}

/// Same as `transcode_to_mp4_with_progress`, applying user `TranscodeOptions` (optional Cover
/// viewport crop + downward-only bitrate cap).
pub fn transcode_to_mp4_with_options(
    input_path: &str,
    preset: ImportResolution,
    options: TranscodeOptions,
    progress: Option<&Arc<TranscodeProgress>>,
    batch_idx: u32,
) -> Result<PathBuf, String> {
    unsafe {
        let com_inited = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let mf_ok = MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok();
        let res = if mf_ok {
            let r = transcode_inner(input_path, preset, options, progress, batch_idx);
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
#[allow(clippy::too_many_arguments)]
unsafe fn apply_hq_codec_api(
    sink: &IMFSinkWriter,
    stream_idx: u32,
    bitrate: u32,
    max_bitrate: u32,
    enc_quality: u32,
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
    let vbv_bytes = (bitrate / 2).max(1_000_000);
    set_u32(
        &CODECAPI_AVENC_COMMON_RATE_CONTROL_MODE,
        RATE_CONTROL_PEAK_CONSTRAINED_VBR,
    );
    set_u32(&CODECAPI_AVENC_COMMON_MEAN_BIT_RATE, bitrate);
    set_u32(&CODECAPI_AVENC_COMMON_MAX_BIT_RATE, max_bitrate);
    set_u32(&CODECAPI_AVEncCommonBufferSize, vbv_bytes);
    set_u32(&CODECAPI_AVENC_COMMON_QUALITY_VS_SPEED, 100);
    set_u32(&CODECAPI_AVEncCommonQuality, enc_quality.clamp(65, 92));
    set_u32(&CODECAPI_AVENC_H264_CABAC_ENABLE, 1);
    set_u32(&CODECAPI_AVENC_MPV_GOP_SIZE, gop_size);
    set_u32(&CODECAPI_AVENC_MPV_DEFAULT_B_PICTURE_COUNT, b_frames);
    set_u32(&CODECAPI_AVENC_VIDEO_MAX_NUM_REF_FRAME, max_ref);
}

#[allow(clippy::too_many_arguments)]
unsafe fn try_open_sink_writer(
    tmp_path: &Path,
    gpu: Option<&GpuContext>,
    dst_w: u32,
    dst_h: u32,
    dst_fps: u32,
    bitrate: u32,
    max_bitrate: u32,
    enc_quality: u32,
    full_range: bool,
) -> Result<(IMFSinkWriter, u32), String> {
    let mut last_err = String::new();
    let (max_ref, b_frames) = choose_encoder_dpb_profile(dst_w, dst_h);
    let clamped_max = max_bitrate.max(bitrate).min(140_000_000);
    let clamped_q = enc_quality.clamp(65, 92);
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
                        let _ = attrs.SetUINT32(&CODECAPI_AVENC_COMMON_MAX_BIT_RATE, clamped_max);
                        let _ = attrs.SetUINT32(&CODECAPI_AVENC_COMMON_QUALITY_VS_SPEED, 100);
                        let _ = attrs.SetUINT32(&CODECAPI_AVEncCommonQuality, clamped_q);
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
            clamped_max,
            clamped_q,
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


#[allow(clippy::too_many_arguments)]
unsafe fn run_encode_pass(
    gpu: &GpuContext,
    mut decoder: VideoDecoder,
    tmp_path: &Path,
    crop_rect: (u32, u32, u32, u32),
    dst_w: u32,
    dst_h: u32,
    src_fps: f64,
    dst_fps: u32,
    bitrate: u32,
    max_bitrate: u32,
    enc_quality: u32,
    output_full_range: bool,
    total_dur_hns: Option<i64>,
    progress: Option<&Arc<TranscodeProgress>>,
    batch_idx: u32,
) -> Result<i64, String> {
    let (crop_x, crop_y, crop_w, crop_h) = crop_rect;
    let mut scaler = GpuScaler::new(gpu, crop_w, crop_h, dst_w, dst_h)?;

    // Prefer GPU-direct hardware H.264 encoder (supports 4K & encodes at 100+ fps);
    // fall back cleanly to tightly-packed CPU NV12 if GPU sink writer refuses initialization.
    let (sink, stream_idx, use_gpu_direct) = match try_open_sink_writer(
        tmp_path,
        Some(gpu),
        dst_w,
        dst_h,
        dst_fps,
        bitrate,
        max_bitrate,
        enc_quality,
        output_full_range,
    ) {
        Ok((s, idx)) => (s, idx, true),
        Err(_) => {
            let (s, idx) = try_open_sink_writer(
                tmp_path,
                None,
                dst_w,
                dst_h,
                dst_fps,
                bitrate,
                max_bitrate,
                enc_quality,
                output_full_range,
            )?;
            (s, idx, false)
        }
    };

    let cpu_rt_tex = if use_gpu_direct {
        None
    } else {
        Some(create_nv12_rt_texture(gpu, dst_w, dst_h)?)
    };
    let cpu_staging_tex = if use_gpu_direct {
        None
    } else {
        Some(create_nv12_staging_texture(gpu, dst_w, dst_h)?)
    };

    let mut first_src_ts: Option<i64> = None;
    let mut written_frames: i64 = 0;

    let encode_res: Result<(), String> = (|| {
        while let Some(frame) = decoder
            .read_next_frame_no_loop(gpu)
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

            let eff_src_x = frame.display_offset_x.saturating_add(crop_x);
            let eff_src_y = frame.display_offset_y.saturating_add(crop_y);
            let eff_src_w = (crop_w.min(frame.display_width.saturating_sub(crop_x)) & !1).max(2);
            let eff_src_h = (crop_h.min(frame.display_height.saturating_sub(crop_y)) & !1).max(2);

            let sample = if use_gpu_direct {
                let out_tex = create_nv12_rt_texture(gpu, dst_w, dst_h)?;
                let mut src_desc = D3D11_TEXTURE2D_DESC::default();
                frame.texture.GetDesc(&mut src_desc);
                let expected_cs = if output_full_range {
                    crate::player::decoder::VideoColorSpace::Bt709Full
                } else {
                    crate::player::decoder::VideoColorSpace::Bt709Studio
                };
                let can_direct_copy = src_desc.Format == DXGI_FORMAT_NV12
                    && frame.color_space == expected_cs
                    && eff_src_w == dst_w
                    && eff_src_h == dst_h
                    && (eff_src_x & 1) == 0
                    && (eff_src_y & 1) == 0
                    && eff_src_x.saturating_add(dst_w) <= src_desc.Width
                    && eff_src_y.saturating_add(dst_h) <= src_desc.Height;
                if can_direct_copy {
                    // Bit-exact NV12 copy: bypasses VideoProcessor chroma/spatial filtering completely!
                    let src_box = D3D11_BOX {
                        left: eff_src_x,
                        top: eff_src_y,
                        front: 0,
                        right: eff_src_x + dst_w,
                        bottom: eff_src_y + dst_h,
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
                        eff_src_x,
                        eff_src_y,
                        eff_src_w,
                        eff_src_h,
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
                    eff_src_x,
                    eff_src_y,
                    eff_src_w,
                    eff_src_h,
                    frame.color_space,
                    output_full_range,
                    rt,
                    written_frames as u32,
                )?;
                build_packed_cpu_nv12_sample(gpu, rt, stg, dst_w, dst_h, out_ts, frame_dur_hns)?
            };

            sink.WriteSample(stream_idx, &sample)
                .map_err(|e| format!("WriteSample failed: {e}"))?;
            written_frames += 1;

            if let Some(p) = progress {
                let frac = match total_dur_hns {
                    Some(dur) if dur > 0 => (frame.timestamp_hns.max(0) as f64 / dur as f64).clamp(0.0, 0.96),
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

    // Always drop sink & decoder BEFORE returning so Windows releases file handles cleanly!
    drop(sink);
    drop(decoder);
    encode_res?;
    Ok(written_frames)
}

unsafe fn transcode_inner(
    input_path: &str,
    preset: ImportResolution,
    options: TranscodeOptions,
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

    let decoder =
        VideoDecoder::open(input_path, &gpu).map_err(|e| format!("open source failed: {e}"))?;
    let total_dur_hns = decoder.duration_hns();
    let src_w = decoder.width.max(2);
    let src_h = decoder.height.max(2);
    let src_fps = (decoder.native_fps as f64).clamp(1.0, 240.0);
    let output_full_range = matches!(
        decoder.color_space,
        crate::player::decoder::VideoColorSpace::Bt709Full
            | crate::player::decoder::VideoColorSpace::Bt601Full
    );

    let crop_rect @ (_, _, crop_w, crop_h) = match options.crop {
        Some(spec) => compute_transcode_crop_rect(src_w, src_h, spec),
        None => (0, 0, src_w, src_h),
    };

    let (dst_w, dst_h, base_bitrate) = compute_target_size_for_preset(crop_w, crop_h, preset);
    let dst_fps: u32 = choose_transcode_fps(src_fps, preset);
    let raw_bytes = std::fs::metadata(in_p).map(|m| m.len()).unwrap_or(0);
    let crop_area_ratio = ((crop_w as f64 * crop_h as f64)
        / (src_w as f64 * src_h as f64).max(1.0))
    .clamp(0.15, 1.0);
    let (bitrate, max_bitrate, enc_quality) = resolve_downward_bitrate(
        preset,
        dst_w,
        dst_h,
        dst_fps,
        base_bitrate,
        options.bitrate_percent,
        raw_bytes,
        total_dur_hns,
        crop_area_ratio,
    );

    let mut written_frames = run_encode_pass(
        &gpu,
        decoder,
        &tmp_path,
        crop_rect,
        dst_w,
        dst_h,
        src_fps,
        dst_fps,
        bitrate,
        max_bitrate,
        enc_quality,
        output_full_range,
        total_dur_hns,
        progress,
        batch_idx,
    )?;

    // Post-encode anti-bloat guard: if an already-MP4 source produced a file larger than
    // allowed (either >= original size, or noticeably overshooting the user's chosen percentage),
    // automatically re-encode once with a strictly scaled-down ceiling.
    if is_mp4_file(in_p) && raw_bytes > 0 {
        let out_bytes = std::fs::metadata(&tmp_path).map(|m| m.len()).unwrap_or(0);
        let pct_target_bytes = if options.bitrate_percent > 0 {
            let pct = options.bitrate_percent.clamp(10, 95) as f64 / 100.0;
            ((raw_bytes as f64) * crop_area_ratio * pct * 1.15).round() as u64
        } else {
            raw_bytes
        };
        let ceiling_bytes = pct_target_bytes.min(raw_bytes);
        if out_bytes >= ceiling_bytes {
            let desired_bytes = if options.bitrate_percent > 0 {
                let pct = options.bitrate_percent.clamp(10, 95) as f64 / 100.0;
                ((raw_bytes as f64) * crop_area_ratio * pct * 0.92).min(raw_bytes as f64 * 0.88)
            } else {
                raw_bytes as f64 * 0.84
            };
            let ratio = (desired_bytes / out_bytes.max(1) as f64).clamp(0.15, 0.92);
            let retry_mean = ((bitrate as f64) * ratio).round().max(250_000.0) as u32;
            let retry_max = ((retry_mean as f64) * 1.15).round() as u32;
            let retry_decoder = VideoDecoder::open(input_path, &gpu)
                .map_err(|e| format!("reopen source failed: {e}"))?;
            written_frames = run_encode_pass(
                &gpu,
                retry_decoder,
                &tmp_path,
                crop_rect,
                dst_w,
                dst_h,
                src_fps,
                dst_fps,
                retry_mean,
                retry_max,
                78,
                output_full_range,
                total_dur_hns,
                progress,
                batch_idx,
            )?;
        }
    }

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

