use std::time::{Duration, Instant};

use windows::core::{IUnknown, Interface, Result, HRESULT};
use windows::Win32::Foundation::{CloseHandle, HANDLE, POINT, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_SRV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Buffer, ID3D11PixelShader, ID3D11RenderTargetView, ID3D11SamplerState,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader, ID3D11VideoContext,
    ID3D11VideoContext1, ID3D11VideoDevice, ID3D11VideoProcessor,
    ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_DECODER,
    D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_BUFFER_DESC,
    D3D11_COMPARISON_NEVER, D3D11_FILTER_MIN_MAG_LINEAR_MIP_POINT, D3D11_SAMPLER_DESC,
    D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_TEX2D_SRV,
    D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP,
    D3D11_USAGE_DEFAULT, D3D11_VIDEO_COLOR, D3D11_VIDEO_COLOR_RGBA,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VIEWPORT,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateSurfaceHandle, IDCompositionEffectGroup, IDCompositionScaleTransform,
    IDCompositionSurface, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_ALPHA_MODE_PREMULTIPLIED,
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_FORMAT_R16G16_UNORM, DXGI_FORMAT_R16_UNORM,
    DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDecodeSwapChain, IDXGIFactory2, IDXGIFactoryMedia, IDXGIResource, IDXGISwapChain1,
    IDXGISwapChain3, DXGI_DECODE_SWAP_CHAIN_DESC, DXGI_MULTIPLANE_OVERLAY_YCbCr_FLAGS,
    DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG_FULLSCREEN_VIDEO, DXGI_SWAP_CHAIN_FLAG_YUV_VIDEO,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};

use super::decoder::{DecodedFrame, VideoColorSpace};
use super::gpu::GpuContext;
use super::RenderPath;
use crate::config::ScaleMode;

const COMPOSITIONOBJECT_ALL_ACCESS: u32 = 0x0003;
/// `DXGI_MULTIPLANE_OVERLAY_YCbCr_FLAG_NOMINAL_RANGE` (Studio 16..235) = 0x1
const MPO_YCBCR_NOMINAL_RANGE: i32 = 0x1;
/// `DXGI_MULTIPLANE_OVERLAY_YCbCr_FLAG_BT709` = 0x2
const MPO_YCBCR_BT709: i32 = 0x2;

/// Two-phase frame presentation handle enabling **immediate `IMFSample` / 4K DPB slice release**
/// BEFORE sleeping until the VBlank deadline:
/// - On Path B / C / D, pixel copy/conversion into the idle backbuffer runs immediately after decode,
///   dropping `DecodedFrame` in < 0.3 ms so D3D11VA never holds an extra 4K slice during the 16-33 ms wait!
/// - At the exact VBlank deadline, `commit_staged()` executes a ~0.02 ms pointer flip (`Present(0, 0)`).
pub enum StagedPresent {
    /// First frame after swapchain creation/resize was already atomically presented & committed.
    AlreadyPresentedOnRebuild,
    /// Path B (`Nv12DirectMpo`), Path C (`VideoProcessorBlt`), or Path D (`UniversalShaderBlt`):
    /// backbuffer 0 is ready to flip, and `DecodedFrame` has ALREADY been dropped!
    FlipBackbufferReady,
    /// Path A (`DecodeSwapChainMpo`): zero-copy overlay references the DPB slice directly until `PresentBuffer`.
    DeferredZeroCopy(DecodedFrame),
}

/// RAII guard for a Win32 DirectComposition surface kernel handle so any early `?` error
/// during swapchain creation or visual attachment never leaks the handle.
struct SurfaceHandleGuard(HANDLE);

impl SurfaceHandleGuard {
    fn into_raw(mut self) -> HANDLE {
        let h = self.0;
        self.0 = HANDLE::default();
        h
    }
}

impl Drop for SurfaceHandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct DecodeSwapChainState {
    surface_handle: HANDLE,
    swapchain: IDXGIDecodeSwapChain,
    bound_tex_ptr: usize,
    tex_w: u32,
    tex_h: u32,
    disp_w: u32,
    disp_h: u32,
    dst_w: u32,
    dst_h: u32,
    color_space: VideoColorSpace,
    scale_mode: ScaleMode,
    cover_offset_x: u8,
}

impl Drop for DecodeSwapChainState {
    fn drop(&mut self) {
        if !self.surface_handle.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.surface_handle);
            }
        }
    }
}

struct Nv12DirectState {
    surface_handle: HANDLE,
    swapchain: IDXGISwapChain1,
    _scale: IDCompositionScaleTransform,
    fmt: DXGI_FORMAT,
    color_space: VideoColorSpace,
    crop_w: u32,
    crop_h: u32,
    dst_w: u32,
    dst_h: u32,
    scale_mode: ScaleMode,
}

impl Drop for Nv12DirectState {
    fn drop(&mut self) {
        if !self.surface_handle.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.surface_handle);
            }
        }
    }
}

struct VideoProcessorState {
    swapchain: IDXGISwapChain1,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    /// Cached `ID3D11VideoProcessorOutputView` per flip-chain backbuffer pointer (`BufferCount = 2`).
    out_views: Vec<(usize, ID3D11VideoProcessorOutputView)>,
    /// Cached `ID3D11VideoProcessorInputView` per DPB `subresource_index` on `cached_in_tex_ptr`
    /// — eliminates 60 kernel/UMD view allocations per second during 4K 60fps playback!
    cached_in_tex_ptr: usize,
    in_views: Vec<(u32, ID3D11VideoProcessorInputView)>,
    last_cs: Option<VideoColorSpace>,
    last_src: Option<RECT>,
    last_dst: Option<RECT>,
    in_w: u32,
    in_h: u32,
    dst_w: u32,
    dst_h: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct YuvShaderParams {
    uv_offset: [f32; 2],
    uv_scale: [f32; 2],
    /// `0` = BT.709, `1` = BT.601, `2` = BT.2020 SDR, `3` = BT.2020 HDR10 PQ
    cs_mode: u32,
    /// `0` = Studio (16..235), `1` = Full (0..255)
    full_range: u32,
    _pad: [u32; 2],
}

struct UniversalShaderState {
    swapchain: IDXGISwapChain1,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    cbuffer: ID3D11Buffer,
    rtvs: Vec<(usize, ID3D11RenderTargetView)>,
    staging_tex: Option<ID3D11Texture2D>,
    staging_fmt: DXGI_FORMAT,
    staging_w: u32,
    staging_h: u32,
    srv_y: Option<ID3D11ShaderResourceView>,
    srv_uv: Option<ID3D11ShaderResourceView>,
    dst_w: u32,
    dst_h: u32,
}

struct DimOverlayState {
    _surface: IDCompositionSurface,
    _scale: IDCompositionScaleTransform,
    dim_percent: u8,
    dst_w: u32,
    dst_h: u32,
}

/// 4-Tier Bulletproof DirectComposition Presenter:
/// - **Tier 1 (Path A)**: Zero-copy NV12 `IDXGIDecodeSwapChain` -> MPO hardware overlay (SDR BT.709/BT.601).
/// - **Tier 2 (Path B)**: Native NV12/P010 Flip Composition SwapChain + `CopySubresourceRegion` + DComp
///   hardware scaling + validated `IDXGISwapChain3::SetColorSpace1` -> MPO hardware overlay.
/// - **Tier 3 (Path C)**: Hardware `ID3D11VideoProcessorBlt` with cached input/output views & HDR10->SDR tone mapping.
/// - **Tier 4 (Path D)**: Universal D3D11 HLSL YUV->RGB + HDR10 ACES tone-mapping shader fallback
///   (handles 5K/8K videos exceeding VideoProcessor limits, legacy/VM GPUs without `ID3D11VideoDevice`, and WARP).
pub struct DirectCompPresenter {
    _target: IDCompositionTarget,
    root_visual: IDCompositionVisual,
    visual: IDCompositionVisual,
    dim_visual: IDCompositionVisual,
    dst_w: u32,
    dst_h: u32,
    scale_mode: ScaleMode,
    cover_offset_x: u8,
    dim_percent: u8,
    pending_fade_in: bool,
    fade_started_at: Option<Instant>,
    fade_effect: Option<IDCompositionEffectGroup>,
    decode_sc: Option<DecodeSwapChainState>,
    decode_sc_blocked: bool,
    nv12_direct: Option<Nv12DirectState>,
    nv12_direct_blocked: bool,
    vp_state: Option<VideoProcessorState>,
    vp_blocked: bool,
    shader_state: Option<UniversalShaderState>,
    dim_state: Option<DimOverlayState>,
    active_content: Option<IUnknown>,
    active_scale: Option<IDCompositionScaleTransform>,
    active_offset: (f32, f32),
    ss_target: Option<IDCompositionTarget>,
    ss_root: Option<IDCompositionVisual>,
    ss_video: Option<IDCompositionVisual>,
    ss_effect: Option<IDCompositionEffectGroup>,
    active_path: RenderPath,
    pub last_mpo_fallback_reason: Option<String>,
}

impl DirectCompPresenter {
    pub fn new(
        gpu: &GpuContext,
        hwnd: windows::Win32::Foundation::HWND,
        dst_w: u32,
        dst_h: u32,
        scale_mode: ScaleMode,
    ) -> Result<Self> {
        unsafe {
            let target = gpu.dcomp.CreateTargetForHwnd(hwnd, false)?;
            let root_visual = gpu.dcomp.CreateVisual()?;
            let visual = gpu.dcomp.CreateVisual()?;
            let dim_visual = gpu.dcomp.CreateVisual()?;
            root_visual.AddVisual(&visual, false, None)?;
            root_visual.AddVisual(&dim_visual, true, Some(&visual))?;
            target.SetRoot(&root_visual)?;
            gpu.dcomp.Commit()?;

            Ok(Self {
                _target: target,
                root_visual,
                visual,
                dim_visual,
                dst_w: dst_w.max(2),
                dst_h: dst_h.max(2),
                scale_mode,
                cover_offset_x: 50,
                dim_percent: 0,
                pending_fade_in: true,
                fade_started_at: None,
                fade_effect: None,
                decode_sc: None,
                decode_sc_blocked: false,
                nv12_direct: None,
                nv12_direct_blocked: false,
                vp_state: None,
                vp_blocked: false,
                shader_state: None,
                dim_state: None,
                active_content: None,
                active_scale: None,
                active_offset: (0.0, 0.0),
                ss_target: None,
                ss_root: None,
                ss_video: None,
                ss_effect: None,
                active_path: RenderPath::Idle,
                last_mpo_fallback_reason: None,
            })
        }
    }

    pub fn set_scale_mode(&mut self, mode: ScaleMode) {
        if self.scale_mode != mode {
            self.scale_mode = mode;
            self.decode_sc = None;
            self.nv12_direct = None;
            if mode != ScaleMode::Contain {
                self.nv12_direct_blocked = false;
            }
        }
    }

    /// Updates horizontal Cover framing offset (`0..=100`, `50` = center) in-place across all 4
    /// render tiers with zero swapchain rebuild and zero flicker!
    pub fn set_cover_offset_x(&mut self, offset_x: u8) {
        self.cover_offset_x = offset_x.min(100);
    }

    /// Re-enables higher-tier probing when switching to a new video so an unsupported 8K/HDR clip
    /// never permanently downgrades subsequent 4K H.264/HEVC clips.
    pub fn reset_mpo_blocks(&mut self) {
        self.decode_sc_blocked = false;
        self.nv12_direct_blocked = false;
        self.vp_blocked = false;
    }

    pub fn set_dim_percent(&mut self, gpu: &GpuContext, dim_percent: u8) {
        let clamped = dim_percent.min(60);
        if self.dim_percent != clamped {
            self.dim_percent = clamped;
            self.update_dim_overlay(gpu);
        }
    }

    pub fn resize(&mut self, gpu: &GpuContext, dst_w: u32, dst_h: u32) {
        let w = dst_w.max(2);
        let h = dst_h.max(2);
        if self.dst_w != w || self.dst_h != h {
            self.dst_w = w;
            self.dst_h = h;
            self.decode_sc = None;
            self.nv12_direct = None;
            self.vp_state = None;
            self.shader_state = None;
            self.update_dim_overlay(gpu);
        }
    }

    pub fn active_path(&self) -> RenderPath {
        self.active_path
    }

    /// Returns `true` if the active swapchain directly pins the D3D11VA decoder's multi-slice DPB
    /// texture array (`Path A: IDXGIDecodeSwapChain`).
    pub fn is_holding_dpb(&self) -> bool {
        self.decode_sc.is_some()
    }

    /// Flushes DirectComposition and waits for the next DWM VSync pass so a newly presented
    /// freeze or resume surface is guaranteed composited on screen before tearing down decoders.
    pub fn wait_for_vsync_commit(&self, gpu: &GpuContext) {
        unsafe {
            let _ = gpu.dcomp.Commit();
            let _ = DwmFlush();
        }
    }

    /// Cancels a pending fade-in when seamlessly resuming live decoding on top of an already
    /// visible frozen frame of the same wallpaper.
    pub fn cancel_pending_fade_in(&mut self) {
        self.pending_fade_in = false;
    }

    /// Seamlessly transfers the currently visible frame off the decoder's 16-20 slice DPB texture
    /// array onto a standalone 2-buffer composition swapchain so `VideoDecoder` can be dropped
    /// during `Paused` state with zero visual flash and 90%+ decode RAM/VRAM reclaimed!
    pub fn detach_dpb_for_pause_freeze(
        &mut self,
        gpu: &GpuContext,
        freeze_frame: Option<&DecodedFrame>,
    ) {
        if self.decode_sc.is_none() {
            return;
        }
        if let Some(frame) = freeze_frame {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe {
                frame.texture.GetDesc(&mut desc);
            }
            if self.can_use_nv12_direct(gpu, frame, &desc) {
                if let Ok(done_on_rebuild) = self.stage_nv12_direct(gpu, frame, &desc) {
                    if !done_on_rebuild {
                        let _ = self.flip_active_swapchain();
                    }
                    unsafe {
                        gpu.context.Flush();
                    }
                    self.wait_for_vsync_commit(gpu);
                    self.active_path = RenderPath::Nv12DirectMpo;
                    return;
                }
            }
            if gpu.has_video_support {
                if let Ok(done_on_rebuild) = self.stage_video_processor(gpu, frame, &desc) {
                    if !done_on_rebuild {
                        let _ = self.flip_active_swapchain();
                    }
                    unsafe {
                        gpu.context.Flush();
                    }
                    self.wait_for_vsync_commit(gpu);
                    self.active_path = RenderPath::VideoProcessorBlt;
                    return;
                }
            }
            if let Ok(done_on_rebuild) = self.stage_universal_shader(gpu, frame, &desc) {
                if !done_on_rebuild {
                    let _ = self.flip_active_swapchain();
                }
                unsafe {
                    gpu.context.Flush();
                }
                self.wait_for_vsync_commit(gpu);
                self.active_path = RenderPath::UniversalShaderBlt;
            }
        }
    }

    /// Arms a 250ms hardware-composited DWM cubic ease-out fade-in on the next presented frame.
    /// Automatically detaches the effect group after 320ms so pure zero-shader MPO resumes.
    pub fn request_fade_in(&mut self) {
        self.pending_fade_in = true;
    }

    /// Attaches a topmost borderless screensaver HWND to the **exact same DirectComposition
    /// swapchain/surface** currently feeding the desktop wallpaper (zero extra VRAM, zero seek,
    /// same timeline across all 4 render tiers) with a 300ms hardware cubic ease-in fade.
    pub fn attach_screensaver(
        &mut self,
        gpu: &GpuContext,
        ss_hwnd: windows::Win32::Foundation::HWND,
    ) -> Result<()> {
        unsafe {
            let target = gpu.dcomp.CreateTargetForHwnd(ss_hwnd, true)?;
            let root = gpu.dcomp.CreateVisual()?;
            let video = gpu.dcomp.CreateVisual()?;
            root.AddVisual(&video, false, None)?;

            if let Some(ref content) = self.active_content {
                let _ = video.SetOffsetX2(self.active_offset.0);
                let _ = video.SetOffsetY2(self.active_offset.1);
                if let Some(ref scale) = self.active_scale {
                    let _ = video.SetTransform(scale);
                }
                let _ = video.SetContent(content);
            }

            let mut effect_opt = None;
            if let (Ok(group), Ok(anim)) = (
                gpu.dcomp.CreateEffectGroup(),
                gpu.dcomp.CreateAnimation(),
            ) {
                const T: f32 = 0.30;
                let c1 = 3.0 / T;
                let c2 = -3.0 / (T * T);
                let c3 = 1.0 / (T * T * T);
                let _ = anim.AddCubic(0.0, 0.0, c1, c2, c3);
                let _ = anim.End(T as f64, 1.0);
                let _ = group.SetOpacity(&anim);
                if root.SetEffect(&group).is_ok() {
                    effect_opt = Some(group);
                }
            }

            target.SetRoot(&root)?;
            gpu.dcomp.Commit()?;
            self.ss_target = Some(target);
            self.ss_root = Some(root);
            self.ss_video = Some(video);
            self.ss_effect = effect_opt;
            Ok(())
        }
    }

    /// Starts a smooth 320ms hardware cubic fade-out (`1.0 -> 0.0`) of the topmost screensaver
    /// visual while the exact same video frame keeps gliding underneath on the desktop wallpaper.
    pub fn begin_screensaver_fade_out(&mut self, gpu: &GpuContext) {
        let Some(ref root) = self.ss_root else {
            return;
        };
        unsafe {
            if let (Ok(group), Ok(anim)) = (
                gpu.dcomp.CreateEffectGroup(),
                gpu.dcomp.CreateAnimation(),
            ) {
                const T: f32 = 0.32;
                // Smooth cubic ease-out from 1.0 -> 0.0
                let c1 = -3.0 / T;
                let c2 = 3.0 / (T * T);
                let c3 = -1.0 / (T * T * T);
                let _ = anim.AddCubic(0.0, 1.0, c1, c2, c3);
                let _ = anim.End(T as f64, 0.0);
                let _ = group.SetOpacity(&anim);
                if root.SetEffect(&group).is_ok() {
                    self.ss_effect = Some(group);
                    let _ = gpu.dcomp.Commit();
                }
            }
        }
    }

    /// Tears down the screensaver DirectComposition target & visual (0 overhead when inactive).
    pub fn detach_screensaver(&mut self, gpu: &GpuContext) {
        if self.ss_target.is_none() && self.ss_video.is_none() {
            return;
        }
        unsafe {
            if let Some(ref root) = self.ss_root {
                let _ = root.SetEffect(None);
            }
            if let Some(ref video) = self.ss_video {
                let _ = video.SetContent(None);
                let _ = video.SetTransform(None);
            }
        }
        self.ss_effect = None;
        self.ss_video = None;
        self.ss_root = None;
        self.ss_target = None;
        unsafe {
            let _ = gpu.dcomp.Commit();
        }
    }

    fn bind_video_content(
        &mut self,
        content: &IUnknown,
        scale: Option<&IDCompositionScaleTransform>,
        offset_x: f32,
        offset_y: f32,
    ) -> Result<()> {
        unsafe {
            self.visual.SetOffsetX2(offset_x)?;
            self.visual.SetOffsetY2(offset_y)?;
            if let Some(s) = scale {
                self.visual.SetTransform(s)?;
            } else {
                let _ = self.visual.SetTransform(None);
            }
            self.visual.SetContent(content)?;

            if let Some(ref ss_v) = self.ss_video {
                let _ = ss_v.SetOffsetX2(offset_x);
                let _ = ss_v.SetOffsetY2(offset_y);
                if let Some(s) = scale {
                    let _ = ss_v.SetTransform(s);
                } else {
                    let _ = ss_v.SetTransform(None);
                }
                let _ = ss_v.SetContent(content);
            }
        }
        self.active_content = Some(content.clone());
        self.active_scale = scale.cloned();
        self.active_offset = (offset_x, offset_y);
        Ok(())
    }

    /// Drops all swapchain / video processor / shader GPU buffers (used during Hibernate).
    pub fn release_surfaces(&mut self, gpu: &GpuContext) {
        self.detach_screensaver(gpu);
        self.active_content = None;
        self.active_scale = None;
        self.active_offset = (0.0, 0.0);
        self.decode_sc = None;
        self.nv12_direct = None;
        self.vp_state = None;
        self.shader_state = None;
        self.dim_state = None;
        self.fade_effect = None;
        self.fade_started_at = None;
        self.pending_fade_in = true;
        self.active_path = RenderPath::Idle;
        unsafe {
            let _ = self.root_visual.SetEffect(None);
            let _ = self.visual.SetContent(None);
            let _ = self.visual.SetTransform(None);
            let _ = self.visual.SetOffsetX2(0.0);
            let _ = self.visual.SetOffsetY2(0.0);
            let _ = self.dim_visual.SetContent(None);
            let _ = self.dim_visual.SetTransform(None);
            let _ = gpu.dcomp.Commit();
        }
    }

    fn sync_fade_animation(&mut self, gpu: &GpuContext, commit_now: bool) {
        if self.pending_fade_in {
            self.pending_fade_in = false;
            unsafe {
                if let (Ok(group), Ok(anim)) = (
                    gpu.dcomp.CreateEffectGroup(),
                    gpu.dcomp.CreateAnimation(),
                ) {
                    const T: f32 = 0.25;
                    let c1 = 3.0 / T;
                    let c2 = -3.0 / (T * T);
                    let c3 = 1.0 / (T * T * T);
                    let _ = anim.AddCubic(0.0, 0.0, c1, c2, c3);
                    let _ = anim.End(T as f64, 1.0);
                    let _ = group.SetOpacity(&anim);
                    if self.root_visual.SetEffect(&group).is_ok() {
                        self.fade_effect = Some(group);
                        self.fade_started_at = Some(Instant::now());
                        if commit_now {
                            let _ = gpu.dcomp.Commit();
                        }
                    }
                }
            }
        } else if let Some(started) = self.fade_started_at {
            if started.elapsed() >= Duration::from_millis(320) {
                self.fade_started_at = None;
                self.fade_effect = None;
                unsafe {
                    let _ = self.root_visual.SetEffect(None);
                    if commit_now {
                        let _ = gpu.dcomp.Commit();
                    }
                }
            }
        }
    }

    /// Updates the 2x2 premultiplied-black DirectComposition tint visual (16 bytes VRAM, 0 shaders).
    fn update_dim_overlay(&mut self, gpu: &GpuContext) {
        if self.dim_percent == 0 {
            if self.dim_state.is_some() {
                self.dim_state = None;
                unsafe {
                    let _ = self.dim_visual.SetContent(None);
                    let _ = self.dim_visual.SetTransform(None);
                    let _ = gpu.dcomp.Commit();
                }
            }
            return;
        }

        let needs_rebuild = match &self.dim_state {
            None => true,
            Some(st) => {
                st.dim_percent != self.dim_percent
                    || st.dst_w != self.dst_w
                    || st.dst_h != self.dst_h
            }
        };
        if !needs_rebuild {
            return;
        }

        unsafe {
            let Ok(surface) = gpu.dcomp.CreateSurface(
                2,
                2,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            ) else {
                return;
            };

            let mut offset = POINT::default();
            if let Ok(tex) = surface.BeginDraw::<ID3D11Texture2D>(None, &mut offset) {
                let alpha = ((self.dim_percent as f32 / 100.0) * 255.0).round() as u8;
                let px: [u8; 16] = [
                    0, 0, 0, alpha, 0, 0, 0, alpha, 0, 0, 0, alpha, 0, 0, 0, alpha,
                ];
                let dst_box = D3D11_BOX {
                    left: offset.x as u32,
                    top: offset.y as u32,
                    front: 0,
                    right: offset.x as u32 + 2,
                    bottom: offset.y as u32 + 2,
                    back: 1,
                };
                gpu.context
                    .UpdateSubresource(&tex, 0, Some(&dst_box), px.as_ptr() as *const _, 8, 0);
                drop(tex);
                let _ = surface.EndDraw();

                if let Ok(scale) = gpu.dcomp.CreateScaleTransform() {
                    let _ = scale.SetScaleX2(self.dst_w as f32 / 2.0);
                    let _ = scale.SetScaleY2(self.dst_h as f32 / 2.0);
                    let _ = self.dim_visual.SetTransform(&scale);
                    let _ = self.dim_visual.SetContent(&surface);
                    let _ = gpu.dcomp.Commit();
                    self.dim_state = Some(DimOverlayState {
                        _surface: surface,
                        _scale: scale,
                        dim_percent: self.dim_percent,
                        dst_w: self.dst_w,
                        dst_h: self.dst_h,
                    });
                }
            }
        }
    }

    fn can_use_nv12_direct(
        &self,
        gpu: &GpuContext,
        frame: &DecodedFrame,
        desc: &D3D11_TEXTURE2D_DESC,
    ) -> bool {
        if self.nv12_direct_blocked || self.scale_mode == ScaleMode::Contain {
            return false;
        }
        if desc.Format != DXGI_FORMAT_NV12 && desc.Format != DXGI_FORMAT_P010 {
            return false;
        }
        // Cross-PC HDR color safety: on SDR monitors, never feed raw HDR10 PQ YUV directly into a
        // composition swapchain (many drivers fail to tone-map YUV PQ overlays, washing out colors).
        // Route HDR10 on SDR monitors to Tier 3/4 hardware HDR->SDR tone mapping instead!
        if frame.color_space.is_hdr() && !gpu.is_hdr_display() {
            return false;
        }
        // 4K P010 VRAM optimization on smaller displays (e.g. 4K 10-bit clip on a 1080p laptop panel):
        // a 4K P010 swapchain uses 50.1 MB VRAM vs only 16.6 MB for a 1080p Tier 3 swapchain!
        if desc.Format == DXGI_FORMAT_P010 {
            let src_px = (frame.display_width as u64) * (frame.display_height as u64);
            let dst_px = (self.dst_w as u64) * (self.dst_h as u64);
            if src_px > dst_px.saturating_mul(2) {
                return false;
            }
        }
        true
    }

    /// Single-step presentation helper (used by `--self-test`).
    pub fn present(&mut self, gpu: &GpuContext, frame: &DecodedFrame) -> Result<()> {
        if self.dim_percent > 0 && self.dim_state.is_none() {
            self.update_dim_overlay(gpu);
        }
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe {
            frame.texture.GetDesc(&mut desc);
        }

        if self.can_try_decode_sc(frame, &desc) {
            match self.present_decode_swapchain_now(gpu, frame, &desc) {
                Ok(()) => {
                    self.active_path = RenderPath::DecodeSwapChainMpo;
                    self.sync_fade_animation(gpu, true);
                    return Ok(());
                }
                Err(e) => {
                    self.record_path_a_rejection(e, &desc);
                }
            }
        }

        if self.can_use_nv12_direct(gpu, frame, &desc) {
            match self.stage_nv12_direct(gpu, frame, &desc) {
                Ok(presented_on_rebuild) => {
                    if !presented_on_rebuild {
                        self.flip_active_swapchain()?;
                    }
                    self.active_path = RenderPath::Nv12DirectMpo;
                    self.last_mpo_fallback_reason = None;
                    self.sync_fade_animation(gpu, true);
                    return Ok(());
                }
                Err(e) => {
                    self.record_path_b_rejection(e, &desc);
                }
            }
        }

        if !self.vp_blocked && gpu.has_video_support {
            match self.stage_video_processor(gpu, frame, &desc) {
                Ok(presented_on_rebuild) => {
                    if !presented_on_rebuild {
                        self.flip_active_swapchain()?;
                    }
                    self.active_path = RenderPath::VideoProcessorBlt;
                    self.sync_fade_animation(gpu, true);
                    return Ok(());
                }
                Err(e) => {
                    self.last_mpo_fallback_reason =
                        Some(format!("Path C VideoProcessor rejected: {e}"));
                    self.vp_state = None;
                    self.vp_blocked = true;
                }
            }
        }

        let presented_on_rebuild = self.stage_universal_shader(gpu, frame, &desc)?;
        if !presented_on_rebuild {
            self.flip_active_swapchain()?;
        }
        self.active_path = RenderPath::UniversalShaderBlt;
        self.sync_fade_animation(gpu, true);
        Ok(())
    }

    /// Phase 1 of 4K low-VRAM playback: stages `frame` into the GPU presentation pipeline BEFORE
    /// the inter-frame wait and consumes `frame` by value on Path B/C/D so its `IMFSample` and
    /// 4K DPB texture slice return to the hardware decoder pool immediately!
    pub fn stage_frame(&mut self, gpu: &GpuContext, frame: DecodedFrame) -> Result<StagedPresent> {
        if self.dim_percent > 0 && self.dim_state.is_none() {
            self.update_dim_overlay(gpu);
        }

        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe {
            frame.texture.GetDesc(&mut desc);
        }

        // Tier 1 (Path A): Zero-copy NV12 DecodeSwapChain -> MPO (SDR BT.709/BT.601 DPB array).
        if self.can_try_decode_sc(&frame, &desc) {
            if self.decode_sc_needs_rebuild(&frame, &desc) {
                match self.present_decode_swapchain_now(gpu, &frame, &desc) {
                    Ok(()) => {
                        self.active_path = RenderPath::DecodeSwapChainMpo;
                        drop(frame);
                        return Ok(StagedPresent::AlreadyPresentedOnRebuild);
                    }
                    Err(e) => {
                        self.record_path_a_rejection(e, &desc);
                    }
                }
            } else {
                self.active_path = RenderPath::DecodeSwapChainMpo;
                return Ok(StagedPresent::DeferredZeroCopy(frame));
            }
        }

        // Tier 2 (Path B): Native NV12/P010 Flip Composition SwapChain + CopySubresourceRegion -> MPO!
        if self.can_use_nv12_direct(gpu, &frame, &desc) {
            match self.stage_nv12_direct(gpu, &frame, &desc) {
                Ok(presented_on_rebuild) => {
                    self.active_path = RenderPath::Nv12DirectMpo;
                    self.last_mpo_fallback_reason = None;
                    drop(frame); // Immediately release 4K DPB slice before sleeping!
                    return Ok(if presented_on_rebuild {
                        StagedPresent::AlreadyPresentedOnRebuild
                    } else {
                        StagedPresent::FlipBackbufferReady
                    });
                }
                Err(e) => {
                    self.record_path_b_rejection(e, &desc);
                }
            }
        }

        // Tier 3 (Path C): Hardware D3D11 VideoProcessorBlt with cached Input/Output Views.
        if !self.vp_blocked && gpu.has_video_support {
            match self.stage_video_processor(gpu, &frame, &desc) {
                Ok(presented_on_rebuild) => {
                    self.active_path = RenderPath::VideoProcessorBlt;
                    drop(frame); // Immediately release 4K DPB slice before sleeping!
                    return Ok(if presented_on_rebuild {
                        StagedPresent::AlreadyPresentedOnRebuild
                    } else {
                        StagedPresent::FlipBackbufferReady
                    });
                }
                Err(e) => {
                    self.last_mpo_fallback_reason =
                        Some(format!("Path C VideoProcessor rejected: {e}"));
                    self.vp_state = None;
                    self.vp_blocked = true;
                }
            }
        }

        // Tier 4 (Path D): Universal D3D11 YUV->RGB + HDR10 Tone-Mapping Pixel Shader fallback.
        let presented_on_rebuild = self.stage_universal_shader(gpu, &frame, &desc)?;
        self.active_path = RenderPath::UniversalShaderBlt;
        drop(frame); // Immediately release 4K DPB slice before sleeping!
        Ok(if presented_on_rebuild {
            StagedPresent::AlreadyPresentedOnRebuild
        } else {
            StagedPresent::FlipBackbufferReady
        })
    }

    /// Phase 2 of 4K low-VRAM playback: fires at the exact VBlank deadline (~0.02 ms pointer flip).
    pub fn commit_staged(&mut self, gpu: &GpuContext, staged: StagedPresent) -> Result<()> {
        match staged {
            StagedPresent::AlreadyPresentedOnRebuild => {
                self.sync_fade_animation(gpu, true);
                Ok(())
            }
            StagedPresent::FlipBackbufferReady => {
                self.flip_active_swapchain()?;
                self.sync_fade_animation(gpu, true);
                Ok(())
            }
            StagedPresent::DeferredZeroCopy(frame) => {
                let target_offset = self.cover_offset_x;
                let dst_w = self.dst_w;
                let dst_h = self.dst_h;
                let scale_mode = self.scale_mode;
                let res = if let Some(ref mut st) = self.decode_sc {
                    unsafe {
                        if st.cover_offset_x != target_offset {
                            let mut desc = D3D11_TEXTURE2D_DESC::default();
                            frame.texture.GetDesc(&mut desc);
                            let (src_rect, _) = compute_frame_layout(
                                &frame,
                                &desc,
                                dst_w,
                                dst_h,
                                scale_mode,
                                target_offset,
                                true,
                            );
                            let _ = st.swapchain.SetSourceRect(&src_rect);
                            st.cover_offset_x = target_offset;
                        }
                        st.swapchain
                            .PresentBuffer(frame.subresource_index, 0, DXGI_PRESENT(0))
                            .ok()
                    }
                } else {
                    Ok(())
                };
                drop(frame);
                res?;
                self.sync_fade_animation(gpu, true);
                Ok(())
            }
        }
    }

    fn flip_active_swapchain(&self) -> Result<()> {
        unsafe {
            if let Some(ref st) = self.nv12_direct {
                return st.swapchain.Present(0, DXGI_PRESENT(0)).ok();
            }
            if let Some(ref st) = self.vp_state {
                return st.swapchain.Present(0, DXGI_PRESENT(0)).ok();
            }
            if let Some(ref st) = self.shader_state {
                return st.swapchain.Present(0, DXGI_PRESENT(0)).ok();
            }
        }
        Ok(())
    }

    fn can_try_decode_sc(&self, frame: &DecodedFrame, desc: &D3D11_TEXTURE2D_DESC) -> bool {
        // `IDXGIDecodeSwapChain::SetColorSpace` only supports BT.601/BT.709 8-bit YCbCr flags;
        // never route 10-bit P010 / BT.2020 HDR10 through Path A or colors will shift on other GPUs!
        !self.decode_sc_blocked
            && frame.is_hw_decode
            && (desc.BindFlags & D3D11_BIND_DECODER.0 as u32) != 0
            && desc.Format == DXGI_FORMAT_NV12
            && !frame.color_space.is_bt2020()
    }

    fn record_path_a_rejection(&mut self, e: windows::core::Error, desc: &D3D11_TEXTURE2D_DESC) {
        self.last_mpo_fallback_reason = Some(format!(
            "Path A rejected: {e} (tex {}x{} fmt={:?} array={} bind=0x{:X})",
            desc.Width, desc.Height, desc.Format, desc.ArraySize, desc.BindFlags
        ));
        self.decode_sc = None;
        self.decode_sc_blocked = true;
    }

    fn record_path_b_rejection(&mut self, e: windows::core::Error, desc: &D3D11_TEXTURE2D_DESC) {
        self.last_mpo_fallback_reason = Some(format!(
            "Path B NV12/P010 MPO rejected: {e} (tex {}x{} fmt={:?} bind=0x{:X})",
            desc.Width, desc.Height, desc.Format, desc.BindFlags
        ));
        self.nv12_direct = None;
        self.nv12_direct_blocked = true;
    }

    fn decode_sc_needs_rebuild(&self, frame: &DecodedFrame, desc: &D3D11_TEXTURE2D_DESC) -> bool {
        let raw_ptr = frame.texture.as_raw() as usize;
        match &self.decode_sc {
            None => true,
            Some(st) => {
                st.bound_tex_ptr != raw_ptr
                    || st.tex_w != desc.Width
                    || st.tex_h != desc.Height
                    || st.disp_w != frame.display_width
                    || st.disp_h != frame.display_height
                    || st.dst_w != self.dst_w
                    || st.dst_h != self.dst_h
                    || st.color_space != frame.color_space
                    || st.scale_mode != self.scale_mode
            }
        }
    }

    fn present_decode_swapchain_now(
        &mut self,
        gpu: &GpuContext,
        frame: &DecodedFrame,
        desc: &D3D11_TEXTURE2D_DESC,
    ) -> Result<()> {
        let raw_ptr = frame.texture.as_raw() as usize;
        if self.decode_sc_needs_rebuild(frame, desc) {
            self.decode_sc = None;
            self.nv12_direct = None;
            self.vp_state = None;
            self.shader_state = None;

            unsafe {
                let _ = self.visual.SetTransform(None);
                let _ = self.visual.SetOffsetX2(0.0);
                let _ = self.visual.SetOffsetY2(0.0);

                let surface_guard = SurfaceHandleGuard(
                    DCompositionCreateSurfaceHandle(COMPOSITIONOBJECT_ALL_ACCESS, None)?,
                );
                let surface_handle = surface_guard.0;
                let factory_media: IDXGIFactoryMedia = gpu.factory.cast()?;
                let yuv_resource: IDXGIResource = frame.texture.cast()?;
                let sc_desc = DXGI_DECODE_SWAP_CHAIN_DESC { Flags: 0 };

                let swapchain = factory_media.CreateDecodeSwapChainForCompositionSurfaceHandle(
                    &gpu.device,
                    surface_handle,
                    &sc_desc,
                    &yuv_resource,
                    None,
                )?;

                let (src_rect, dst_rect) = compute_frame_layout(
                    frame,
                    desc,
                    self.dst_w,
                    self.dst_h,
                    self.scale_mode,
                    self.cover_offset_x,
                    true,
                );

                // Explicitly declare YCbCr matrix & studio/full range on DecodeSwapChain!
                let mut mpo_cs = 0i32;
                if matches!(
                    frame.color_space,
                    VideoColorSpace::Bt709Studio | VideoColorSpace::Bt601Studio
                ) {
                    mpo_cs |= MPO_YCBCR_NOMINAL_RANGE;
                }
                if matches!(
                    frame.color_space,
                    VideoColorSpace::Bt709Studio | VideoColorSpace::Bt709Full
                ) {
                    mpo_cs |= MPO_YCBCR_BT709;
                }
                let _ = swapchain.SetColorSpace(DXGI_MULTIPLANE_OVERLAY_YCbCr_FLAGS(mpo_cs));

                swapchain.SetSourceRect(&src_rect)?;
                swapchain.SetTargetRect(&dst_rect)?;
                swapchain.SetDestSize(self.dst_w, self.dst_h)?;

                // Publish frame 0 BEFORE attaching to the DComp visual tree (zero black flash).
                swapchain
                    .PresentBuffer(frame.subresource_index, 0, DXGI_PRESENT(0))
                    .ok()?;

                let dcomp_surface = gpu.dcomp.CreateSurfaceFromHandle(surface_handle)?;
                let content: IUnknown = dcomp_surface.cast()?;
                self.bind_video_content(&content, None, 0.0, 0.0)?;
                self.sync_fade_animation(gpu, false);
                gpu.dcomp.Commit()?;

                self.decode_sc = Some(DecodeSwapChainState {
                    surface_handle: surface_guard.into_raw(),
                    swapchain,
                    bound_tex_ptr: raw_ptr,
                    tex_w: desc.Width,
                    tex_h: desc.Height,
                    disp_w: frame.display_width,
                    disp_h: frame.display_height,
                    dst_w: self.dst_w,
                    dst_h: self.dst_h,
                    color_space: frame.color_space,
                    scale_mode: self.scale_mode,
                    cover_offset_x: self.cover_offset_x,
                });
                return Ok(());
            }
        }

        let target_offset = self.cover_offset_x;
        let dst_w = self.dst_w;
        let dst_h = self.dst_h;
        let scale_mode = self.scale_mode;
        if let Some(ref mut st) = self.decode_sc {
            unsafe {
                if st.cover_offset_x != target_offset {
                    let (src_rect, _) = compute_frame_layout(
                        frame,
                        desc,
                        dst_w,
                        dst_h,
                        scale_mode,
                        target_offset,
                        true,
                    );
                    let _ = st.swapchain.SetSourceRect(&src_rect);
                    st.cover_offset_x = target_offset;
                }
                st.swapchain
                    .PresentBuffer(frame.subresource_index, 0, DXGI_PRESENT(0))
                    .ok()?;
            }
        }
        Ok(())
    }

    /// Stages `frame` into the Path B NV12/P010 composition swapchain backbuffer.
    /// Returns `Ok(true)` if rebuilt & already presented atomically, or `Ok(false)` if staged in backbuffer 0.
    fn stage_nv12_direct(
        &mut self,
        gpu: &GpuContext,
        frame: &DecodedFrame,
        desc: &D3D11_TEXTURE2D_DESC,
    ) -> Result<bool> {
        let (src_rect, dst_rect) = compute_frame_layout(
            frame,
            desc,
            self.dst_w,
            self.dst_h,
            self.scale_mode,
            self.cover_offset_x,
            true,
        );
        let crop_w = (((src_rect.right - src_rect.left) as u32) & !1).max(2);
        let crop_h = (((src_rect.bottom - src_rect.top) as u32) & !1).max(2);

        let needs_rebuild = match &self.nv12_direct {
            None => true,
            Some(st) => {
                st.fmt != desc.Format
                    || st.color_space != frame.color_space
                    || st.crop_w != crop_w
                    || st.crop_h != crop_h
                    || st.dst_w != self.dst_w
                    || st.dst_h != self.dst_h
                    || st.scale_mode != self.scale_mode
            }
        };

        if needs_rebuild {
            self.decode_sc = None;
            self.nv12_direct = None;
            self.vp_state = None;
            self.shader_state = None;

            unsafe {
                let surface_guard = SurfaceHandleGuard(
                    DCompositionCreateSurfaceHandle(COMPOSITIONOBJECT_ALL_ACCESS, None)?,
                );
                let surface_handle = surface_guard.0;
                let factory_media: IDXGIFactoryMedia = gpu.factory.cast()?;

                // Progressive 3-flag compatibility negotiation across Intel / AMD / NVIDIA WDDM drivers:
                // some legacy drivers reject `FULLSCREEN_VIDEO` even though they support YUV MPO flip chains!
                let flag_tiers = [
                    (DXGI_SWAP_CHAIN_FLAG_YUV_VIDEO.0 | DXGI_SWAP_CHAIN_FLAG_FULLSCREEN_VIDEO.0)
                        as u32,
                    DXGI_SWAP_CHAIN_FLAG_YUV_VIDEO.0 as u32,
                    0u32,
                ];
                let mut created_sc: Option<IDXGISwapChain1> = None;
                let mut last_err = None;
                for flags in flag_tiers {
                    let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
                        Width: crop_w,
                        Height: crop_h,
                        Format: desc.Format,
                        Stereo: false.into(),
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                        BufferCount: 2,
                        Scaling: DXGI_SCALING_STRETCH,
                        SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                        AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                        Flags: flags,
                    };
                    match factory_media.CreateSwapChainForCompositionSurfaceHandle(
                        &gpu.device,
                        surface_handle,
                        &sc_desc,
                        None,
                    ) {
                        Ok(sc) => {
                            created_sc = Some(sc);
                            break;
                        }
                        Err(e) => last_err = Some(e),
                    }
                }
                let swapchain = match created_sc {
                    Some(sc) => sc,
                    None => return Err(last_err.unwrap()),
                };

                // Strictly verify & apply exact YCbCr ColorSpace! If a driver does not support presenting
                // this YCbCr color space (e.g. BT.2020 on an older driver), reject Path B cleanly so
                // Tier 3 VideoProcessor converts it accurately instead of washing out desktop colors!
                let target_cs = frame.color_space.to_dxgi_ycbcr();
                let sc3: IDXGISwapChain3 = swapchain.cast()?;
                let support = sc3.CheckColorSpaceSupport(target_cs)?;
                if (support & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32) == 0 {
                    return Err(windows::core::Error::from(HRESULT(-2005270527))); // DXGI_ERROR_INVALID_CALL
                }
                sc3.SetColorSpace1(target_cs)?;

                let backbuffer: ID3D11Texture2D = swapchain.GetBuffer(0)?;
                let src_box = D3D11_BOX {
                    left: src_rect.left as u32,
                    top: src_rect.top as u32,
                    front: 0,
                    right: (src_rect.left as u32 + crop_w).min(desc.Width),
                    bottom: (src_rect.top as u32 + crop_h).min(desc.Height),
                    back: 1,
                };
                gpu.context.CopySubresourceRegion(
                    &backbuffer,
                    0,
                    0,
                    0,
                    0,
                    &frame.texture,
                    frame.subresource_index,
                    Some(&src_box),
                );
                swapchain.Present(0, DXGI_PRESENT(0)).ok()?;

                let dcomp_surface = gpu.dcomp.CreateSurfaceFromHandle(surface_handle)?;
                let scale = gpu.dcomp.CreateScaleTransform()?;
                let sx = (dst_rect.right - dst_rect.left) as f32 / crop_w as f32;
                let sy = (dst_rect.bottom - dst_rect.top) as f32 / crop_h as f32;
                scale.SetScaleX2(sx)?;
                scale.SetScaleY2(sy)?;

                let content: IUnknown = dcomp_surface.cast()?;
                self.bind_video_content(
                    &content,
                    Some(&scale),
                    dst_rect.left as f32,
                    dst_rect.top as f32,
                )?;
                self.sync_fade_animation(gpu, false);
                gpu.dcomp.Commit()?;

                self.nv12_direct = Some(Nv12DirectState {
                    surface_handle: surface_guard.into_raw(),
                    swapchain,
                    _scale: scale,
                    fmt: desc.Format,
                    color_space: frame.color_space,
                    crop_w,
                    crop_h,
                    dst_w: self.dst_w,
                    dst_h: self.dst_h,
                    scale_mode: self.scale_mode,
                });
                return Ok(true);
            }
        }

        let st = self.nv12_direct.as_ref().unwrap();
        unsafe {
            let backbuffer: ID3D11Texture2D = st.swapchain.GetBuffer(0)?;
            let src_box = D3D11_BOX {
                left: src_rect.left as u32,
                top: src_rect.top as u32,
                front: 0,
                right: (src_rect.left as u32 + crop_w).min(desc.Width),
                bottom: (src_rect.top as u32 + crop_h).min(desc.Height),
                back: 1,
            };
            gpu.context.CopySubresourceRegion(
                &backbuffer,
                0,
                0,
                0,
                0,
                &frame.texture,
                frame.subresource_index,
                Some(&src_box),
            );
        }
        Ok(false)
    }

    /// Stages `frame` via hardware `ID3D11VideoProcessorBlt` with cached Input & Output Views.
    /// Returns `Ok(true)` if rebuilt & already presented atomically, or `Ok(false)` if staged in backbuffer 0.
    fn stage_video_processor(
        &mut self,
        gpu: &GpuContext,
        frame: &DecodedFrame,
        desc: &D3D11_TEXTURE2D_DESC,
    ) -> Result<bool> {
        let needs_rebuild = match &self.vp_state {
            None => true,
            Some(st) => {
                st.in_w != desc.Width
                    || st.in_h != desc.Height
                    || st.dst_w != self.dst_w
                    || st.dst_h != self.dst_h
            }
        };

        if needs_rebuild {
            self.decode_sc = None;
            self.nv12_direct = None;
            self.vp_state = None;
            self.shader_state = None;

            unsafe {
                let _ = self.visual.SetTransform(None);
                let _ = self.visual.SetOffsetX2(0.0);
                let _ = self.visual.SetOffsetY2(0.0);

                let factory2: IDXGIFactory2 = gpu.factory.cast()?;
                let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
                    Width: self.dst_w,
                    Height: self.dst_h,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    Stereo: false.into(),
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: 2,
                    Scaling: DXGI_SCALING_STRETCH,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                    AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                    Flags: 0,
                };
                let swapchain =
                    factory2.CreateSwapChainForComposition(&gpu.device, &sc_desc, None)?;

                let video_device: ID3D11VideoDevice = gpu.device.cast()?;
                let video_context: ID3D11VideoContext = gpu.context.cast()?;
                let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                    InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                    InputWidth: desc.Width,
                    InputHeight: desc.Height,
                    OutputWidth: self.dst_w,
                    OutputHeight: self.dst_h,
                    Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
                    ..Default::default()
                };
                let enumerator = video_device.CreateVideoProcessorEnumerator(&content_desc)?;
                let processor = video_device.CreateVideoProcessor(&enumerator, 0)?;

                let bg_black = D3D11_VIDEO_COLOR {
                    Anonymous: windows::Win32::Graphics::Direct3D11::D3D11_VIDEO_COLOR_0 {
                        RGBA: D3D11_VIDEO_COLOR_RGBA {
                            R: 0.0,
                            G: 0.0,
                            B: 0.0,
                            A: 1.0,
                        },
                    },
                };
                video_context.VideoProcessorSetOutputBackgroundColor(&processor, false, &bg_black);

                self.vp_state = Some(VideoProcessorState {
                    swapchain,
                    video_device,
                    video_context,
                    enumerator,
                    processor,
                    out_views: Vec::with_capacity(2),
                    cached_in_tex_ptr: 0,
                    in_views: Vec::with_capacity(24),
                    last_cs: None,
                    last_src: None,
                    last_dst: None,
                    in_w: desc.Width,
                    in_h: desc.Height,
                    dst_w: self.dst_w,
                    dst_h: self.dst_h,
                });
            }
        }

        let st = self.vp_state.as_mut().unwrap();
        let (src_rect, dst_rect) = compute_frame_layout(
            frame,
            desc,
            self.dst_w,
            self.dst_h,
            self.scale_mode,
            self.cover_offset_x,
            false,
        );
        let out_rect = RECT {
            left: 0,
            top: 0,
            right: self.dst_w as i32,
            bottom: self.dst_h as i32,
        };

        unsafe {
            if st.last_cs != Some(frame.color_space) {
                if let Ok(vc1) = st.video_context.cast::<ID3D11VideoContext1>() {
                    vc1.VideoProcessorSetStreamColorSpace1(
                        &st.processor,
                        0,
                        frame.color_space.to_dxgi_ycbcr(),
                    );
                    vc1.VideoProcessorSetOutputColorSpace1(
                        &st.processor,
                        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                    );
                }
                st.last_cs = Some(frame.color_space);
            }

            let backbuffer: ID3D11Texture2D = st.swapchain.GetBuffer(0)?;
            let bb_ptr = backbuffer.as_raw() as usize;
            let out_view =
                if let Some((_, existing)) = st.out_views.iter().find(|(p, _)| *p == bb_ptr) {
                    existing.clone()
                } else {
                    let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                        ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                        Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                            Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                        },
                    };
                    let mut created = None;
                    st.video_device.CreateVideoProcessorOutputView(
                        &backbuffer,
                        &st.enumerator,
                        &out_desc,
                        Some(&mut created),
                    )?;
                    let view = created.unwrap();
                    if st.out_views.len() >= 4 {
                        st.out_views.clear();
                    }
                    st.out_views.push((bb_ptr, view.clone()));
                    view
                };

            // Zero-alloc cached `ID3D11VideoProcessorInputView` lookup per DPB slice:
            let tex_ptr = frame.texture.as_raw() as usize;
            if st.cached_in_tex_ptr != tex_ptr {
                st.in_views.clear();
                st.cached_in_tex_ptr = tex_ptr;
            }
            let in_view = if let Some((_, existing)) = st
                .in_views
                .iter()
                .find(|(sub, _)| *sub == frame.subresource_index)
            {
                existing.clone()
            } else {
                let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    FourCC: 0,
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPIV {
                            MipSlice: 0,
                            ArraySlice: frame.subresource_index,
                        },
                    },
                };
                let mut created = None;
                st.video_device.CreateVideoProcessorInputView(
                    &frame.texture,
                    &st.enumerator,
                    &in_desc,
                    Some(&mut created),
                )?;
                let view = created.unwrap();
                if st.in_views.len() < 32 {
                    st.in_views.push((frame.subresource_index, view.clone()));
                }
                view
            };

            if st.last_src != Some(src_rect) || st.last_dst != Some(dst_rect) {
                st.video_context
                    .VideoProcessorSetStreamSourceRect(&st.processor, 0, true, Some(&src_rect));
                st.video_context
                    .VideoProcessorSetStreamDestRect(&st.processor, 0, true, Some(&dst_rect));
                st.video_context
                    .VideoProcessorSetOutputTargetRect(&st.processor, true, Some(&out_rect));
                st.last_src = Some(src_rect);
                st.last_dst = Some(dst_rect);
            }

            let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: std::mem::ManuallyDrop::new(Some(in_view)),
                ..Default::default()
            }];
            let blt_res = st
                .video_context
                .VideoProcessorBlt(&st.processor, &out_view, 0, &streams);

            std::mem::ManuallyDrop::drop(&mut streams[0].pInputSurface);
            blt_res?;

            if needs_rebuild {
                st.swapchain.Present(0, DXGI_PRESENT(0)).ok()?;
                let content: IUnknown = st.swapchain.cast()?;
                self.bind_video_content(&content, None, 0.0, 0.0)?;
            }
        }

        if needs_rebuild {
            self.sync_fade_animation(gpu, false);
            unsafe {
                gpu.dcomp.Commit()?;
            }
            return Ok(true);
        }

        Ok(false)
    }

    /// Tier 4 Universal D3D11 Pixel-Shader Presenter: guarantees 100% cross-machine playback even on
    /// 5K/8K videos exceeding `ID3D11VideoProcessor` size caps, legacy GPUs without `VIDEO_SUPPORT`, or WARP.
    fn stage_universal_shader(
        &mut self,
        gpu: &GpuContext,
        frame: &DecodedFrame,
        desc: &D3D11_TEXTURE2D_DESC,
    ) -> Result<bool> {
        if desc.Format != DXGI_FORMAT_NV12 && desc.Format != DXGI_FORMAT_P010 {
            return Err(windows::core::Error::from(HRESULT(-2005270527)));
        }

        let needs_rebuild = match &self.shader_state {
            None => true,
            Some(st) => st.dst_w != self.dst_w || st.dst_h != self.dst_h,
        };

        if needs_rebuild {
            self.decode_sc = None;
            self.nv12_direct = None;
            self.vp_state = None;
            self.shader_state = None;

            unsafe {
                let _ = self.visual.SetTransform(None);
                let _ = self.visual.SetOffsetX2(0.0);
                let _ = self.visual.SetOffsetY2(0.0);

                let mut vs = None;
                gpu.device
                    .CreateVertexShader(UNIVERSAL_YUV_VS_DXBC, None, Some(&mut vs))?;
                let mut ps = None;
                gpu.device
                    .CreatePixelShader(UNIVERSAL_YUV_PS_DXBC, None, Some(&mut ps))?;

                let samp_desc = D3D11_SAMPLER_DESC {
                    Filter: D3D11_FILTER_MIN_MAG_LINEAR_MIP_POINT,
                    AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    ComparisonFunc: D3D11_COMPARISON_NEVER,
                    MaxLOD: f32::MAX,
                    ..Default::default()
                };
                let mut sampler = None;
                gpu.device
                    .CreateSamplerState(&samp_desc, Some(&mut sampler))?;

                let cb_desc = D3D11_BUFFER_DESC {
                    ByteWidth: std::mem::size_of::<YuvShaderParams>() as u32,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    ..Default::default()
                };
                let mut cbuffer = None;
                gpu.device
                    .CreateBuffer(&cb_desc, None, Some(&mut cbuffer))?;

                let factory2: IDXGIFactory2 = gpu.factory.cast()?;
                let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
                    Width: self.dst_w,
                    Height: self.dst_h,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    Stereo: false.into(),
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: 2,
                    Scaling: DXGI_SCALING_STRETCH,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                    AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                    Flags: 0,
                };
                let swapchain =
                    factory2.CreateSwapChainForComposition(&gpu.device, &sc_desc, None)?;

                self.shader_state = Some(UniversalShaderState {
                    swapchain,
                    vs: vs.unwrap(),
                    ps: ps.unwrap(),
                    sampler: sampler.unwrap(),
                    cbuffer: cbuffer.unwrap(),
                    rtvs: Vec::with_capacity(2),
                    staging_tex: None,
                    staging_fmt: DXGI_FORMAT::default(),
                    staging_w: 0,
                    staging_h: 0,
                    srv_y: None,
                    srv_uv: None,
                    dst_w: self.dst_w,
                    dst_h: self.dst_h,
                });
            }
        }

        let st = self.shader_state.as_mut().unwrap();
        let (src_rect, dst_rect) = compute_frame_layout(
            frame,
            desc,
            self.dst_w,
            self.dst_h,
            self.scale_mode,
            self.cover_offset_x,
            true,
        );

        unsafe {
            let tex_w = (desc.Width & !1).max(2);
            let tex_h = (desc.Height & !1).max(2);
            if st.staging_tex.is_none()
                || st.staging_fmt != desc.Format
                || st.staging_w != tex_w
                || st.staging_h != tex_h
            {
                let srv_tex_desc = D3D11_TEXTURE2D_DESC {
                    Width: tex_w,
                    Height: tex_h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: desc.Format,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut new_tex = None;
                gpu.device
                    .CreateTexture2D(&srv_tex_desc, None, Some(&mut new_tex))?;
                let tex = new_tex.unwrap();

                let (fmt_y, fmt_uv) = if desc.Format == DXGI_FORMAT_P010 {
                    (DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R16G16_UNORM)
                } else {
                    (DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM)
                };
                let srv_y_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                    Format: fmt_y,
                    ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_SRV {
                            MostDetailedMip: 0,
                            MipLevels: 1,
                        },
                    },
                };
                let srv_uv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                    Format: fmt_uv,
                    ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_SRV {
                            MostDetailedMip: 0,
                            MipLevels: 1,
                        },
                    },
                };
                let mut sy = None;
                let mut suv = None;
                gpu.device
                    .CreateShaderResourceView(&tex, Some(&srv_y_desc), Some(&mut sy))?;
                gpu.device
                    .CreateShaderResourceView(&tex, Some(&srv_uv_desc), Some(&mut suv))?;

                st.staging_tex = Some(tex);
                st.staging_fmt = desc.Format;
                st.staging_w = tex_w;
                st.staging_h = tex_h;
                st.srv_y = sy;
                st.srv_uv = suv;
            }

            let srv_tex = st.staging_tex.as_ref().unwrap();
            let copy_box = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: tex_w,
                bottom: tex_h,
                back: 1,
            };
            gpu.context.CopySubresourceRegion(
                srv_tex,
                0,
                0,
                0,
                0,
                &frame.texture,
                frame.subresource_index,
                Some(&copy_box),
            );

            let backbuffer: ID3D11Texture2D = st.swapchain.GetBuffer(0)?;
            let bb_ptr = backbuffer.as_raw() as usize;
            let rtv = if let Some((_, existing)) = st.rtvs.iter().find(|(p, _)| *p == bb_ptr) {
                existing.clone()
            } else {
                let mut created = None;
                gpu.device
                    .CreateRenderTargetView(&backbuffer, None, Some(&mut created))?;
                let v = created.unwrap();
                if st.rtvs.len() >= 4 {
                    st.rtvs.clear();
                }
                st.rtvs.push((bb_ptr, v.clone()));
                v
            };

            if self.scale_mode == ScaleMode::Contain {
                gpu.context
                    .ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 1.0]);
            }

            let params = YuvShaderParams {
                uv_offset: [
                    src_rect.left as f32 / tex_w as f32,
                    src_rect.top as f32 / tex_h as f32,
                ],
                uv_scale: [
                    (src_rect.right - src_rect.left) as f32 / tex_w as f32,
                    (src_rect.bottom - src_rect.top) as f32 / tex_h as f32,
                ],
                cs_mode: match frame.color_space {
                    VideoColorSpace::Bt709Studio | VideoColorSpace::Bt709Full => 0,
                    VideoColorSpace::Bt601Studio | VideoColorSpace::Bt601Full => 1,
                    VideoColorSpace::Bt2020Sdr => 2,
                    VideoColorSpace::Bt2020Hdr10 => 3,
                },
                full_range: u32::from(matches!(
                    frame.color_space,
                    VideoColorSpace::Bt709Full | VideoColorSpace::Bt601Full
                )),
                _pad: [0; 2],
            };
            gpu.context.UpdateSubresource(
                &st.cbuffer,
                0,
                None,
                &params as *const _ as *const _,
                0,
                0,
            );

            let vp = D3D11_VIEWPORT {
                TopLeftX: dst_rect.left as f32,
                TopLeftY: dst_rect.top as f32,
                Width: (dst_rect.right - dst_rect.left).max(1) as f32,
                Height: (dst_rect.bottom - dst_rect.top).max(1) as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            gpu.context.RSSetViewports(Some(&[vp]));
            gpu.context
                .OMSetRenderTargets(Some(&[Some(rtv)]), None);
            gpu.context
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            gpu.context.VSSetShader(&st.vs, None);
            gpu.context.PSSetShader(&st.ps, None);
            gpu.context
                .VSSetConstantBuffers(0, Some(&[Some(st.cbuffer.clone())]));
            gpu.context
                .PSSetConstantBuffers(0, Some(&[Some(st.cbuffer.clone())]));
            gpu.context
                .PSSetSamplers(0, Some(&[Some(st.sampler.clone())]));
            gpu.context.PSSetShaderResources(
                0,
                Some(&[st.srv_y.clone(), st.srv_uv.clone()]),
            );
            gpu.context.Draw(3, 0);
            // Unbind SRVs/RTV cleanly so D3D11 never hazards on subsequent CopySubresourceRegion/Present.
            gpu.context.PSSetShaderResources(0, Some(&[None, None]));
            gpu.context.OMSetRenderTargets(None, None);

            if needs_rebuild {
                st.swapchain.Present(0, DXGI_PRESENT(0)).ok()?;
                let content: IUnknown = st.swapchain.cast()?;
                self.bind_video_content(&content, None, 0.0, 0.0)?;
            }
        }

        if needs_rebuild {
            self.sync_fade_animation(gpu, false);
            unsafe {
                gpu.dcomp.Commit()?;
            }
            return Ok(true);
        }

        Ok(false)
    }
}

/// Precompiled at build time in `build.rs` into native DXBC bytecode (`vs_4_0` / `ps_4_0`):
/// zero runtime `d3dcompiler_47.dll` loading (~6 MB RAM saved) and 0 ms instant Tier 4 startup!
const UNIVERSAL_YUV_VS_DXBC: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/universal_yuv_vs.dxbc"));
const UNIVERSAL_YUV_PS_DXBC: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/universal_yuv_ps.dxbc"));

fn compute_frame_layout(
    frame: &DecodedFrame,
    desc: &D3D11_TEXTURE2D_DESC,
    dst_w: u32,
    dst_h: u32,
    mode: ScaleMode,
    cover_offset_x: u8,
    even_align: bool,
) -> (RECT, RECT) {
    let max_w = if even_align {
        (desc.Width & !1).max(2)
    } else {
        desc.Width.max(2)
    };
    let max_h = if even_align {
        (desc.Height & !1).max(2)
    } else {
        desc.Height.max(2)
    };
    let ox = frame.display_offset_x.min(max_w.saturating_sub(2));
    let oy = frame.display_offset_y.min(max_h.saturating_sub(2));
    let sw = frame.display_width.min(max_w.saturating_sub(ox)).max(2);
    let sh = frame.display_height.min(max_h.saturating_sub(oy)).max(2);
    let par = (frame.par_num.max(1) as f64) / (frame.par_den.max(1) as f64);
    let (mut src, dst) = compute_layout_rects_par(
        ox,
        oy,
        sw,
        sh,
        par,
        dst_w,
        dst_h,
        mode,
        cover_offset_x,
        even_align,
    );
    if even_align {
        clamp_even_to_texture(&mut src, max_w as i32, max_h as i32);
    }
    (src, dst)
}

#[allow(clippy::too_many_arguments)]
fn compute_layout_rects_par(
    offset_x: u32,
    offset_y: u32,
    src_w: u32,
    src_h: u32,
    par: f64,
    dst_w: u32,
    dst_h: u32,
    mode: ScaleMode,
    cover_offset_x: u8,
    even_align: bool,
) -> (RECT, RECT) {
    let sw = src_w.max(2) as f64;
    let sh = src_h.max(2) as f64;
    let dw = dst_w.max(2) as f64;
    let dh = dst_h.max(2) as f64;
    let ox = offset_x as i32;
    let oy = offset_y as i32;
    let src_ar = (sw * par) / sh;
    let dst_ar = dw / dh;

    let (mut src, dst) = match mode {
        ScaleMode::Stretch => (
            RECT {
                left: ox,
                top: oy,
                right: ox + src_w as i32,
                bottom: oy + src_h as i32,
            },
            RECT {
                left: 0,
                top: 0,
                right: dst_w as i32,
                bottom: dst_h as i32,
            },
        ),
        ScaleMode::Cover => {
            if src_ar > dst_ar {
                let crop_w = ((sh * dst_ar / par).round() as i32).clamp(2, src_w as i32);
                let extra_w = (src_w as i32 - crop_w).max(0);
                let frac = (cover_offset_x.min(100) as f64) / 100.0;
                let left = ox + ((extra_w as f64 * frac).round() as i32).clamp(0, extra_w);
                (
                    RECT {
                        left,
                        top: oy,
                        right: (left + crop_w).min(ox + src_w as i32),
                        bottom: oy + src_h as i32,
                    },
                    RECT {
                        left: 0,
                        top: 0,
                        right: dst_w as i32,
                        bottom: dst_h as i32,
                    },
                )
            } else {
                let crop_h = ((sw * par / dst_ar).round() as i32).clamp(2, src_h as i32);
                let top = oy + ((src_h as i32 - crop_h) / 2).max(0);
                (
                    RECT {
                        left: ox,
                        top,
                        right: ox + src_w as i32,
                        bottom: (top + crop_h).min(oy + src_h as i32),
                    },
                    RECT {
                        left: 0,
                        top: 0,
                        right: dst_w as i32,
                        bottom: dst_h as i32,
                    },
                )
            }
        }
        ScaleMode::Contain => {
            if src_ar > dst_ar {
                let out_h = ((dw / src_ar).round() as i32).clamp(2, dst_h as i32);
                let top = ((dst_h as i32 - out_h) / 2).max(0);
                (
                    RECT {
                        left: ox,
                        top: oy,
                        right: ox + src_w as i32,
                        bottom: oy + src_h as i32,
                    },
                    RECT {
                        left: 0,
                        top,
                        right: dst_w as i32,
                        bottom: (top + out_h).min(dst_h as i32),
                    },
                )
            } else {
                let out_w = ((dh * src_ar).round() as i32).clamp(2, dst_w as i32);
                let left = ((dst_w as i32 - out_w) / 2).max(0);
                (
                    RECT {
                        left: ox,
                        top: oy,
                        right: ox + src_w as i32,
                        bottom: oy + src_h as i32,
                    },
                    RECT {
                        left,
                        top: 0,
                        right: (left + out_w).min(dst_w as i32),
                        bottom: dst_h as i32,
                    },
                )
            }
        }
    };

    if even_align {
        align_even(&mut src);
    }

    (src, dst)
}

fn align_even(rc: &mut RECT) {
    rc.left &= !1;
    rc.top &= !1;
    rc.right = (rc.right & !1).max(rc.left + 2);
    rc.bottom = (rc.bottom & !1).max(rc.top + 2);
}

/// Guarantees 4:2:0 chroma-aligned `D3D11_BOX` bounds NEVER exceed `max_even_w` / `max_even_h`
/// on odd-dimensioned videos (preventing silent `CopySubresourceRegion` drops on NVIDIA/AMD GPUs!).
fn clamp_even_to_texture(rc: &mut RECT, max_even_w: i32, max_even_h: i32) {
    let mw = (max_even_w & !1).max(2);
    let mh = (max_even_h & !1).max(2);
    rc.left = (rc.left.max(0) & !1).min(mw - 2);
    rc.top = (rc.top.max(0) & !1).min(mh - 2);
    rc.right = (rc.right & !1).clamp(rc.left + 2, mw);
    rc.bottom = (rc.bottom & !1).clamp(rc.top + 2, mh);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_crops_wide_video_to_16_9_and_even_aligns() {
        let (src, dst) = compute_layout_rects_par(
            0,
            0,
            2560,
            1080,
            1.0,
            1920,
            1080,
            ScaleMode::Cover,
            50,
            true,
        );
        assert_eq!(dst.left, 0);
        assert_eq!(dst.top, 0);
        assert_eq!(dst.right, 1920);
        assert_eq!(dst.bottom, 1080);
        assert_eq!(src.right - src.left, 1920);
        assert_eq!(src.left, 320);
        assert_eq!(src.left % 2, 0);
        assert_eq!(src.right % 2, 0);

        // Far-left (0) and far-right (100) horizontal Cover offsets crop exact edges
        let (src_l, _) = compute_layout_rects_par(
            0,
            0,
            2560,
            1080,
            1.0,
            1920,
            1080,
            ScaleMode::Cover,
            0,
            true,
        );
        assert_eq!(src_l.left, 0);
        assert_eq!(src_l.right, 1920);

        let (src_r, _) = compute_layout_rects_par(
            0,
            0,
            2560,
            1080,
            1.0,
            1920,
            1080,
            ScaleMode::Cover,
            100,
            true,
        );
        assert_eq!(src_r.left, 640);
        assert_eq!(src_r.right, 2560);
    }

    #[test]
    fn odd_dimension_texture_box_never_overflows_bounds() {
        // Simulate an odd-dimensioned 3839x2159 video -> clamped strictly inside 3838x2158 even bounds
        let (mut src, _) = compute_layout_rects_par(
            1,
            1,
            3839,
            2159,
            1.0,
            3840,
            2160,
            ScaleMode::Stretch,
            50,
            true,
        );
        clamp_even_to_texture(&mut src, 3838, 2158);
        assert!(src.left >= 0 && src.left % 2 == 0);
        assert!(src.top >= 0 && src.top % 2 == 0);
        assert!(src.right <= 3838 && src.right % 2 == 0 && src.right >= src.left + 2);
        assert!(src.bottom <= 2158 && src.bottom % 2 == 0 && src.bottom >= src.top + 2);
    }

    #[test]
    fn precompiled_universal_yuv_dxbc_has_valid_magic() {
        assert!(UNIVERSAL_YUV_VS_DXBC.len() > 64);
        assert!(UNIVERSAL_YUV_PS_DXBC.len() > 128);
        assert_eq!(&UNIVERSAL_YUV_VS_DXBC[0..4], b"DXBC");
        assert_eq!(&UNIVERSAL_YUV_PS_DXBC[0..4], b"DXBC");
    }
}
