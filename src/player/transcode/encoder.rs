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
    MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use crate::config::{atomic_replace_file, AppConfig, ImportResolution};
use crate::player::decoder::{FrameRate, VideoDecoder, VideoColorSpace};
use crate::player::gpu::GpuContext;

use super::family::{compute_copy_path, compute_output_path, output_exists};
use super::plan::{
    choose_encoder_dpb_profile, choose_transcode_fps, compute_target_size_for_preset,
    compute_transcode_crop_rect, resolve_downward_bitrate, transcode_timestamp,
    SourceTimeline, TranscodeOptions, TranscodeProgress,
};

/// H.264 High profile (`eAVEncH264VProfile_High`), required by MF H.264 encoders for 2K/4K.
const H264_PROFILE_HIGH: u32 = 100;
/// `MFVideoTransferMatrix_BT709` = 1.
const YUV_MATRIX_BT709: u32 = 1;
/// Optional H.264 properties are negotiated independently by each encoder.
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
pub(super) struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    pub(super) fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    pub(super) fn disarm(&mut self) {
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

enum ExportTarget {
    Compatibility,
    Copy(ImportResolution),
}

pub(super) fn convert_for_import(
    input_path: &str,
    options: TranscodeOptions,
    progress: Option<&Arc<TranscodeProgress>>,
    batch_idx: u32,
) -> Result<PathBuf, String> {
    export_mp4(
        input_path,
        ExportTarget::Compatibility,
        options,
        progress,
        batch_idx,
    )
}

/// Export an explicitly selected performance copy with its own cache and DPB profile.
pub fn transcode_to_mp4_with_options(
    input_path: &str,
    preset: ImportResolution,
    options: TranscodeOptions,
    progress: Option<&Arc<TranscodeProgress>>,
    batch_idx: u32,
) -> Result<PathBuf, String> {
    export_mp4(
        input_path,
        ExportTarget::Copy(preset),
        options,
        progress,
        batch_idx,
    )
}

fn export_mp4(
    input_path: &str,
    target: ExportTarget,
    options: TranscodeOptions,
    progress: Option<&Arc<TranscodeProgress>>,
    batch_idx: u32,
) -> Result<PathBuf, String> {
    with_encoder(|| unsafe { transcode_inner(input_path, target, options, progress, batch_idx) })
}

pub(super) fn with_encoder<T>(operation: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    unsafe {
        let com_inited = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let mf_ok = MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok();
        let res = if mf_ok {
            let r = operation();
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
    fps: FrameRate,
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
    mt.SetUINT64(&MF_MT_FRAME_RATE, fps.packed())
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
    fps: FrameRate,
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
    mt.SetUINT64(&MF_MT_FRAME_RATE, fps.packed())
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
    let _ = codec_api.SetValue(&CODECAPI_AVENC_H264_CABAC_ENABLE, &VARIANT::from(true));
    set_u32(&CODECAPI_AVENC_MPV_GOP_SIZE, gop_size);
    set_u32(&CODECAPI_AVENC_MPV_DEFAULT_B_PICTURE_COUNT, b_frames);
    set_u32(&CODECAPI_AVENC_VIDEO_MAX_NUM_REF_FRAME, max_ref);
}

#[derive(Clone, Copy)]
pub(super) struct OutputFormat {
    pub width: u32,
    pub height: u32,
    pub rate: FrameRate,
    pub full_range: bool,
    /// Requested maximum reference frames and consecutive B frames.
    pub dpb_profile: (u32, u32),
}

unsafe fn try_open_sink_writer(
    tmp_path: &Path,
    gpu: Option<&GpuContext>,
    format: OutputFormat,
    bitrate: u32,
    max_bitrate: u32,
    enc_quality: u32,
) -> Result<(IMFSinkWriter, u32), String> {
    let mut last_err = String::new();
    let (max_ref, b_frames) = format.dpb_profile;
    let clamped_max = max_bitrate.max(bitrate).min(140_000_000);
    let clamped_q = enc_quality.clamp(65, 92);
    for with_profile in [true, false] {
        let _ = std::fs::remove_file(tmp_path);
        let mut w_attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut w_attrs, 4).map_err(|e| e.to_string())?;
        let w_attrs = w_attrs.unwrap();
        let _ = w_attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
        // Keep the sink's backpressure. Each queued sample owns a full NV12 surface
        // until the encoder consumes it, even when the settings window is minimized.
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

        let enc_out = build_h264_type(
            format.width, format.height, format.rate, bitrate, format.full_range, with_profile,
        )?;
        let stream_idx = match sink.AddStream(&enc_out) {
            Ok(i) => i,
            Err(e) => {
                last_err = format!("add H264 stream failed: {e}");
                continue;
            }
        };

        let enc_in = build_nv12_type(format.width, format.height, format.rate, format.full_range)?;
        let gop_size = (format.rate.fps() * 2.0).round().max(48.0) as u32;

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

pub(super) unsafe fn create_nv12_staging_texture(gpu: &GpuContext, w: u32, h: u32) -> Result<ID3D11Texture2D, String> {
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
    Ok(sample)
}

unsafe fn build_gpu_dxgi_nv12_sample(tex: &ID3D11Texture2D) -> Result<IMFSample, String> {
    let buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, tex, 0, false)
        .map_err(|e| format!("MFCreateDXGISurfaceBuffer failed: {e}"))?;
    if let Ok(b2d) = buf.cast::<IMF2DBuffer>() {
        if let Ok(len) = b2d.GetContiguousLength() {
            let _ = buf.SetCurrentLength(len);
        }
    }
    let sample: IMFSample = MFCreateSample().map_err(|e| e.to_string())?;
    sample.AddBuffer(&buf).map_err(|e| e.to_string())?;
    Ok(sample)
}


#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn run_encode_pass(
    gpu: &GpuContext,
    mut decoder: VideoDecoder,
    tmp_path: &Path,
    crop_rect: (u32, u32, u32, u32),
    format: OutputFormat,
    bitrate: u32,
    max_bitrate: u32,
    enc_quality: u32,
    total_dur_hns: Option<i64>,
    frame_limit: Option<i64>,
    report: impl Fn(f64),
) -> Result<i64, String> {
    let (crop_x, crop_y, crop_w, crop_h) = crop_rect;
    let (dst_w, dst_h) = (format.width, format.height);
    let source_rate = decoder.frame_rate;
    let mut scaler = None;
    let expected_cs = if format.full_range {
        VideoColorSpace::Bt709Full
    } else {
        VideoColorSpace::Bt709Studio
    };
    let open_sink = |device| {
        try_open_sink_writer(tmp_path, device, format, bitrate, max_bitrate, enc_quality)
    };
    let (sink, stream_idx, use_gpu_direct) = match open_sink(Some(gpu)) {
        Ok((s, idx)) => (s, idx, true),
        Err(_) => {
            let (s, idx) = open_sink(None)?;
            (s, idx, false)
        }
    };

    let cpu_buffers = if use_gpu_direct {
        None
    } else {
        Some((
            create_nv12_rt_texture(gpu, dst_w, dst_h)?,
            create_nv12_staging_texture(gpu, dst_w, dst_h)?,
        ))
    };

    let mut timeline = SourceTimeline::default();
    let mut out_ts = 0;
    let mut written_frames: i64 = 0;
    let mut pending: Option<(IMFSample, i64)> = None;
    let nominal_duration = (10_000_000.0 / source_rate.fps()).round().max(1.0) as i64;
    let write = |sample: IMFSample, start: i64, end: i64| -> Result<(), String> {
        sample.SetSampleTime(start).map_err(|e| e.to_string())?;
        sample.SetSampleDuration((end - start).max(1)).map_err(|e| e.to_string())?;
        sink.WriteSample(stream_idx, &sample).map_err(|e| format!("WriteSample failed: {e}"))
    };

    let encode_res: Result<(), String> = (|| {
        while let Some(frame) = decoder
            .read_matching_frame(gpu, false, |pts, _, sample| {
                let duration = sample.GetSampleDuration().ok()
                    .filter(|&d| d > 0)
                    .unwrap_or(nominal_duration);
                let rel_ts = timeline.advance(pts, duration);
                out_ts = transcode_timestamp(rel_ts, source_rate, format.rate);
                pending.as_ref().is_none_or(|(_, ts)| *ts < out_ts)
            })
            .map_err(|e| format!("decode frame failed: {e}"))?
        {
            // The next retained timestamp defines the previous frame's duration.
            // Keep only the independent output sample, never the decoder surface.
            if let Some((sample, start)) = pending.take() {
                write(sample, start, out_ts)?;
                written_frames += 1;
            }

            let eff_src_x = frame.display_offset_x.saturating_add(crop_x);
            let eff_src_y = frame.display_offset_y.saturating_add(crop_y);
            let eff_src_w = (crop_w.min(frame.display_width.saturating_sub(crop_x)) & !1).max(2);
            let eff_src_h = (crop_h.min(frame.display_height.saturating_sub(crop_y)) & !1).max(2);

            // GPU samples must own their texture until the sink releases them.
            // CPU uploads can reuse the same render target for the whole pass.
            let gpu_output;
            let out_tex = if let Some((rt, _)) = &cpu_buffers {
                rt
            } else {
                gpu_output = create_nv12_rt_texture(gpu, dst_w, dst_h)?;
                &gpu_output
            };
            let src_desc = frame.texture_desc;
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
                    out_tex,
                    0,
                    0,
                    0,
                    0,
                    &frame.texture,
                    frame.subresource_index,
                    Some(&src_box),
                );
            } else {
                let scaler = match &mut scaler {
                    Some(s) => s,
                    None => scaler.insert(GpuScaler::new(gpu, eff_src_w, eff_src_h, dst_w, dst_h)?),
                };
                scaler.blit_frame_to_nv12(
                    &frame.texture,
                    frame.subresource_index,
                    eff_src_x,
                    eff_src_y,
                    eff_src_w,
                    eff_src_h,
                    frame.color_space,
                    format.full_range,
                    out_tex,
                    written_frames as u32,
                )?;
            }
            let sample = if let Some((_, staging)) = &cpu_buffers {
                build_packed_cpu_nv12_sample(gpu, out_tex, staging, dst_w, dst_h)?
            } else {
                gpu.context.Flush();
                build_gpu_dxgi_nv12_sample(out_tex)?
            };
            pending = Some((sample, out_ts));
            // The current pending sample already owns the last frame's duration.
            if frame_limit == Some(written_frames + 1) {
                break;
            }
            let frac = match total_dur_hns {
                Some(dur) if dur > 0 => (out_ts as f64 / dur as f64).clamp(0.0, 0.96),
                _ => (1.0 - (-(written_frames as f64) / 240.0).exp()) * 0.94,
            };
            report(frac);
        }

        if let Some((sample, start)) = pending.take() {
            write(sample, start, timeline.end)?;
            written_frames += 1;
        }
        report(0.98);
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
    target: ExportTarget,
    options: TranscodeOptions,
    progress: Option<&Arc<TranscodeProgress>>,
    batch_idx: u32,
) -> Result<PathBuf, String> {
    let in_p = Path::new(input_path);
    if !in_p.exists() {
        return Err("source video does not exist".to_string());
    }

    let (preset, mut out_path) = match target {
        ExportTarget::Compatibility => (
            ImportResolution::Original,
            compute_output_path(in_p, ImportResolution::Original),
        ),
        ExportTarget::Copy(preset) => (preset, compute_copy_path(in_p, preset)),
    };
    if output_exists(in_p, &out_path) {
        if let Some(p) = progress {
            p.set_file_progress(batch_idx, 1.0);
        }
        return Ok(out_path);
    }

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
    let output_full_range = matches!(
        decoder.color_space,
        VideoColorSpace::Bt709Full | VideoColorSpace::Bt601Full
    );

    let crop_rect @ (_, _, crop_w, crop_h) = match options.crop {
        Some(spec) => compute_transcode_crop_rect(src_w, src_h, spec),
        None => (0, 0, src_w, src_h),
    };

    let (dst_w, dst_h, base_bitrate) = compute_target_size_for_preset(crop_w, crop_h, preset);
    let format = OutputFormat {
        width: dst_w,
        height: dst_h,
        rate: choose_transcode_fps(decoder.frame_rate, preset),
        full_range: output_full_range,
        dpb_profile: choose_encoder_dpb_profile(
            dst_w, dst_h, matches!(target, ExportTarget::Copy(ImportResolution::Original)),
        ),
    };
    let raw_bytes = std::fs::metadata(in_p).map(|m| m.len()).unwrap_or(0);
    let crop_area_ratio = ((crop_w as f64 * crop_h as f64)
        / (src_w as f64 * src_h as f64).max(1.0))
    .clamp(0.15, 1.0);
    let (bitrate, max_bitrate, enc_quality) = resolve_downward_bitrate(
        preset,
        dst_w,
        dst_h,
        format.rate.fps().round() as u32,
        base_bitrate,
        options.bitrate_percent,
        raw_bytes,
        total_dur_hns,
        crop_area_ratio,
    );

    let report = |fraction| {
        if let Some(p) = progress {
            p.set_file_progress(batch_idx, fraction);
        }
    };
    let mut written_frames = run_encode_pass(
        &gpu,
        decoder,
        &tmp_path,
        crop_rect,
        format,
        bitrate,
        max_bitrate,
        enc_quality,
        total_dur_hns,
        None,
        report,
    )?;

    // Post-encode anti-bloat guard: if a performance copy is larger than
    // allowed (either >= original size, or noticeably overshooting the user's chosen percentage),
    // automatically re-encode once with a strictly scaled-down ceiling.
    if matches!(target, ExportTarget::Copy(_)) && raw_bytes > 0 {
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
                format,
                retry_mean,
                retry_max,
                78,
                total_dur_hns,
                None,
                // An optional size-control retry must not send the progress bar back to zero.
                |fraction| report(0.98 + fraction * 0.02),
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

