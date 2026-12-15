mod clock;
mod layout;
mod tier_decode_sc;
mod tier_nv12;
mod tier_shader;
mod tier_video_proc;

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
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_ALPHA_MODE_PREMULTIPLIED,
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_FORMAT_R16G16_UNORM, DXGI_FORMAT_R16_UNORM,
    DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDecodeSwapChain, IDXGIFactory2, IDXGIFactoryMedia, IDXGIResource, IDXGISwapChain1, IDXGISwapChain3, DXGI_DECODE_SWAP_CHAIN_DESC,
    DXGI_MULTIPLANE_OVERLAY_YCbCr_FLAGS, DXGI_PRESENT, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG_FULLSCREEN_VIDEO, DXGI_SWAP_CHAIN_FLAG_YUV_VIDEO,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};

use super::decoder::{DecodedFrame, VideoColorSpace};
use super::gpu::GpuContext;
use super::RenderPath;
use crate::config::ScaleMode;

const COMPOSITIONOBJECT_ALL_ACCESS: u32 = 0x0003;

use layout::compute_frame_layout;
use tier_decode_sc::DecodeSwapChainState;
use tier_nv12::Nv12DirectState;
use tier_shader::UniversalShaderState;
use tier_video_proc::VideoProcessorState;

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


struct DimOverlayState {
    _surface: IDCompositionSurface,
    _scale: IDCompositionScaleTransform,
    dim_percent: u8,
    dst_w: u32,
    dst_h: u32,
}

/// Holds the frozen last frame of the previous wallpaper on a standalone (non-DPB) swapchain
/// behind `visual` during a 280ms hardware DComp crossfade, then releases completely so pure
/// zero-shader MPO resumes with 0 extra VRAM.
struct TransitionUnderlay {
    _nv12: Option<Nv12DirectState>,
    _vp: Option<VideoProcessorState>,
    _shader: Option<UniversalShaderState>,
    content: IUnknown,
    scale: Option<IDCompositionScaleTransform>,
    offset: (f32, f32),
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
    underlay_visual: IDCompositionVisual,
    visual: IDCompositionVisual,
    dim_visual: IDCompositionVisual,
    dst_w: u32,
    dst_h: u32,
    scale_mode: ScaleMode,
    cover_offset_x: u8,
    cover_offset_y: u8,
    dim_percent: u8,
    pending_fade_in: bool,
    fade_is_crossfade: bool,
    fade_started_at: Option<Instant>,
    fade_effect: Option<IDCompositionEffectGroup>,
    ss_fade_effect: Option<IDCompositionEffectGroup>,
    underlay: Option<TransitionUnderlay>,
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
    ss_underlay: Option<IDCompositionVisual>,
    ss_video: Option<IDCompositionVisual>,
    ss_clock: Option<IDCompositionVisual>,
    ss_clock_surface: Option<IDCompositionSurface>,
    ss_clock_dims: (u32, u32),
    ss_clock_last_min: Option<u32>,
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
            let underlay_visual = gpu.dcomp.CreateVisual()?;
            let visual = gpu.dcomp.CreateVisual()?;
            let dim_visual = gpu.dcomp.CreateVisual()?;
            root_visual.AddVisual(&underlay_visual, false, None)?;
            root_visual.AddVisual(&visual, true, Some(&underlay_visual))?;
            root_visual.AddVisual(&dim_visual, true, Some(&visual))?;
            target.SetRoot(&root_visual)?;
            gpu.dcomp.Commit()?;

            Ok(Self {
                _target: target,
                root_visual,
                underlay_visual,
                visual,
                dim_visual,
                dst_w: dst_w.max(2),
                dst_h: dst_h.max(2),
                scale_mode,
                cover_offset_x: 50,
                cover_offset_y: 50,
                dim_percent: 0,
                pending_fade_in: true,
                fade_is_crossfade: false,
                fade_started_at: None,
                fade_effect: None,
                ss_fade_effect: None,
                underlay: None,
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
                ss_underlay: None,
                ss_video: None,
                ss_clock: None,
                ss_clock_surface: None,
                ss_clock_dims: (0, 0),
                ss_clock_last_min: None,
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

    /// Updates vertical Cover framing offset (`0..=100`, `50` = center) in-place for portrait/tall
    /// videos across all 4 render tiers with zero swapchain rebuild!
    pub fn set_cover_offset_y(&mut self, offset_y: u8) {
        self.cover_offset_y = offset_y.min(100);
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
            self.clear_underlay(gpu);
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
                    self.active_path = RenderPath::Nv12DirectMpo;
                    return;
                }
            }
            if gpu.has_video_support {
                if let Ok(done_on_rebuild) = self.stage_video_processor(gpu, frame, &desc) {
                    if !done_on_rebuild {
                        let _ = self.flip_active_swapchain();
                    }
                    self.active_path = RenderPath::VideoProcessorBlt;
                    return;
                }
            }
            if let Ok(done_on_rebuild) = self.stage_universal_shader(gpu, frame, &desc) {
                if !done_on_rebuild {
                    let _ = self.flip_active_swapchain();
                }
                self.active_path = RenderPath::UniversalShaderBlt;
            }
        }
    }

    /// Arms a hardware-composited DWM cubic ease-out fade-in on the next presented frame.
    /// Automatically detaches the effect group once complete so pure zero-shader MPO resumes.
    pub fn request_fade_in(&mut self) {
        self.pending_fade_in = true;
    }

    /// Freezes the currently displayed wallpaper frame onto `underlay_visual` (behind `visual`)
    /// BEFORE tearing down the old `VideoDecoder`, guaranteeing zero dual-DPB VRAM spikes and
    /// zero black flash while switching wallpapers. The new video smoothly crossfades in over
    /// 280ms and then releases the underlay completely.
    pub fn capture_transition_underlay(
        &mut self,
        gpu: &GpuContext,
        freeze_frame: Option<&DecodedFrame>,
    ) {
        // If active content hasn't been presented yet (e.g. rapid A -> B -> C switch), keep the
        // existing underlay on screen rather than clearing it to black.
        if self.active_content.is_none() {
            return;
        }
        if self.decode_sc.is_some() {
            self.detach_dpb_for_pause_freeze(gpu, freeze_frame);
            if self.decode_sc.is_some() {
                // Failed to copy off DPB; never pin old DPB across decoder switch.
                self.decode_sc = None;
                return;
            }
        }
        let Some(content) = self.active_content.take() else {
            return;
        };
        let scale = self.active_scale.take();
        let offset = self.active_offset;
        self.active_offset = (0.0, 0.0);

        let underlay = TransitionUnderlay {
            _nv12: self.nv12_direct.take(),
            _vp: self.vp_state.take(),
            _shader: self.shader_state.take(),
            content,
            scale,
            offset,
        };

        unsafe {
            let _ = self.root_visual.SetEffect(None);
            let _ = self.visual.SetEffect(None);
            let _ = self.visual.SetContent(None);
            let _ = self.visual.SetTransform(None);
            let _ = self.underlay_visual.SetOffsetX2(underlay.offset.0);
            let _ = self.underlay_visual.SetOffsetY2(underlay.offset.1);
            if let Some(ref s) = underlay.scale {
                let _ = self.underlay_visual.SetTransform(s);
            } else {
                let _ = self.underlay_visual.SetTransform(None);
            }
            let _ = self.underlay_visual.SetContent(&underlay.content);

            if let Some(ref ss_u) = self.ss_underlay {
                let _ = ss_u.SetOffsetX2(underlay.offset.0);
                let _ = ss_u.SetOffsetY2(underlay.offset.1);
                if let Some(ref s) = underlay.scale {
                    let _ = ss_u.SetTransform(s);
                } else {
                    let _ = ss_u.SetTransform(None);
                }
                let _ = ss_u.SetContent(&underlay.content);
            }
            if let Some(ref ss_v) = self.ss_video {
                let _ = ss_v.SetEffect(None);
                let _ = ss_v.SetContent(None);
                let _ = ss_v.SetTransform(None);
            }
            let _ = gpu.dcomp.Commit();
        }

        self.fade_effect = None;
        self.ss_fade_effect = None;
        self.fade_started_at = None;
        self.fade_is_crossfade = false;
        self.underlay = Some(underlay);
        self.pending_fade_in = true;
    }

    /// Immediately detaches and frees any transition underlay visual & swapchain.
    pub fn clear_underlay(&mut self, gpu: &GpuContext) {
        if self.underlay.is_none() {
            return;
        }
        unsafe {
            let _ = self.underlay_visual.SetContent(None);
            let _ = self.underlay_visual.SetTransform(None);
            let _ = self.visual.SetEffect(None);
            if let Some(ref ss_u) = self.ss_underlay {
                let _ = ss_u.SetContent(None);
                let _ = ss_u.SetTransform(None);
            }
            if let Some(ref ss_v) = self.ss_video {
                let _ = ss_v.SetEffect(None);
            }
            let _ = gpu.dcomp.Commit();
        }
        self.underlay = None;
        self.ss_fade_effect = None;
        if self.fade_is_crossfade {
            self.fade_effect = None;
            self.fade_started_at = None;
            self.fade_is_crossfade = false;
        }
    }

    /// Attaches a topmost borderless screensaver HWND to the **exact same DirectComposition
    /// swapchain/surface** currently feeding the desktop wallpaper (zero extra VRAM, zero seek,
    /// same timeline across all 4 render tiers) with a 300ms hardware cubic ease-in fade.
    pub fn attach_screensaver(
        &mut self,
        gpu: &GpuContext,
        ss_hwnd: windows::Win32::Foundation::HWND,
        show_clock: bool,
    ) -> Result<()> {
        unsafe {
            let target = gpu.dcomp.CreateTargetForHwnd(ss_hwnd, true)?;
            let root = gpu.dcomp.CreateVisual()?;
            let underlay_v = gpu.dcomp.CreateVisual()?;
            let video = gpu.dcomp.CreateVisual()?;
            root.AddVisual(&underlay_v, false, None)?;
            root.AddVisual(&video, true, Some(&underlay_v))?;

            if let Some(ref u) = self.underlay {
                let _ = underlay_v.SetOffsetX2(u.offset.0);
                let _ = underlay_v.SetOffsetY2(u.offset.1);
                if let Some(ref s) = u.scale {
                    let _ = underlay_v.SetTransform(s);
                }
                let _ = underlay_v.SetContent(&u.content);
            }

            if let Some(ref content) = self.active_content {
                let _ = video.SetOffsetX2(self.active_offset.0);
                let _ = video.SetOffsetY2(self.active_offset.1);
                if let Some(ref scale) = self.active_scale {
                    let _ = video.SetTransform(scale);
                }
                let _ = video.SetContent(content);
            }

            let mut clock_visual_opt = None;
            let mut clock_surface_opt = None;
            let mut clock_dims = (0u32, 0u32);
            if show_clock {
                let scale_factor = (self.dst_h as f32 / 1080.0).clamp(0.75, 2.0);
                let cw = ((560.0 * scale_factor).round() as u32).min(self.dst_w.saturating_sub(32)).max(240);
                let ch = ((184.0 * scale_factor).round() as u32).min(self.dst_h / 3).max(96);
                if let (Ok(clock_v), Ok(surf)) = (
                    gpu.dcomp.CreateVisual(),
                    gpu.dcomp.CreateSurface(
                        cw,
                        ch,
                        DXGI_FORMAT_B8G8R8A8_UNORM,
                        DXGI_ALPHA_MODE_PREMULTIPLIED,
                    ),
                ) {
                    let cx = ((self.dst_w.saturating_sub(cw)) as f32 * 0.5).round();
                    let cy = (self.dst_h as f32 * 0.11).round();
                    let _ = clock_v.SetOffsetX2(cx);
                    let _ = clock_v.SetOffsetY2(cy);
                    let _ = clock_v.SetContent(&surf);
                    let _ = root.AddVisual(&clock_v, true, Some(&video));
                    clock_visual_opt = Some(clock_v);
                    clock_surface_opt = Some(surf);
                    clock_dims = (cw, ch);
                }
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
            self.ss_target = Some(target);
            self.ss_root = Some(root);
            self.ss_underlay = Some(underlay_v);
            self.ss_video = Some(video);
            self.ss_clock = clock_visual_opt;
            self.ss_clock_surface = clock_surface_opt;
            self.ss_clock_dims = clock_dims;
            self.ss_clock_last_min = None;
            self.ss_effect = effect_opt;
            self.refresh_screensaver_clock(gpu, false);
            gpu.dcomp.Commit()?;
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
            if let Some(ref u) = self.ss_underlay {
                let _ = u.SetContent(None);
                let _ = u.SetTransform(None);
            }
            if let Some(ref video) = self.ss_video {
                let _ = video.SetEffect(None);
                let _ = video.SetContent(None);
                let _ = video.SetTransform(None);
            }
            if let Some(ref clock) = self.ss_clock {
                let _ = clock.SetContent(None);
            }
        }
        self.ss_effect = None;
        self.ss_fade_effect = None;
        self.ss_clock_surface = None;
        self.ss_clock = None;
        self.ss_clock_dims = (0, 0);
        self.ss_clock_last_min = None;
        self.ss_underlay = None;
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
        self.underlay = None;
        self.active_content = None;
        self.active_scale = None;
        self.active_offset = (0.0, 0.0);
        self.decode_sc = None;
        self.nv12_direct = None;
        self.vp_state = None;
        self.shader_state = None;
        self.dim_state = None;
        self.fade_effect = None;
        self.ss_fade_effect = None;
        self.fade_started_at = None;
        self.fade_is_crossfade = false;
        self.pending_fade_in = true;
        self.active_path = RenderPath::Idle;
        unsafe {
            let _ = self.root_visual.SetEffect(None);
            let _ = self.underlay_visual.SetContent(None);
            let _ = self.underlay_visual.SetTransform(None);
            let _ = self.visual.SetEffect(None);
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
        self.refresh_screensaver_clock(gpu, commit_now);
        if self.pending_fade_in {
            self.pending_fade_in = false;
            let crossfade = self.underlay.is_some();
            unsafe {
                if let (Ok(group), Ok(anim)) = (
                    gpu.dcomp.CreateEffectGroup(),
                    gpu.dcomp.CreateAnimation(),
                ) {
                    let duration: f32 = if crossfade { 0.28 } else { 0.14 };
                    let c1 = 3.0 / duration;
                    let c2 = -3.0 / (duration * duration);
                    let c3 = 1.0 / (duration * duration * duration);
                    let _ = anim.AddCubic(0.0, 0.0, c1, c2, c3);
                    let _ = anim.End(duration as f64, 1.0);
                    let _ = group.SetOpacity(&anim);

                    let applied = if crossfade {
                        let _ = self.root_visual.SetEffect(None);
                        let ok = self.visual.SetEffect(&group).is_ok();
                        if ok {
                            if let Some(ref ss_v) = self.ss_video {
                                if let Ok(ss_group) = gpu.dcomp.CreateEffectGroup() {
                                    let _ = ss_group.SetOpacity(&anim);
                                    if ss_v.SetEffect(&ss_group).is_ok() {
                                        self.ss_fade_effect = Some(ss_group);
                                    }
                                }
                            }
                        }
                        ok
                    } else {
                        let _ = self.visual.SetEffect(None);
                        self.root_visual.SetEffect(&group).is_ok()
                    };

                    if applied {
                        self.fade_effect = Some(group);
                        self.fade_started_at = Some(Instant::now());
                        self.fade_is_crossfade = crossfade;
                        if commit_now {
                            let _ = gpu.dcomp.Commit();
                        }
                    } else if crossfade {
                        self.clear_underlay(gpu);
                    }
                } else if crossfade {
                    self.clear_underlay(gpu);
                }
            }
        } else if let Some(started) = self.fade_started_at {
            let settle_ms = if self.fade_is_crossfade { 330 } else { 180 };
            if started.elapsed() >= Duration::from_millis(settle_ms) {
                let had_underlay = self.underlay.is_some();
                self.fade_started_at = None;
                self.fade_effect = None;
                self.ss_fade_effect = None;
                self.fade_is_crossfade = false;
                unsafe {
                    let _ = self.root_visual.SetEffect(None);
                    let _ = self.visual.SetEffect(None);
                    if had_underlay {
                        let _ = self.underlay_visual.SetContent(None);
                        let _ = self.underlay_visual.SetTransform(None);
                        if let Some(ref ss_u) = self.ss_underlay {
                            let _ = ss_u.SetContent(None);
                            let _ = ss_u.SetTransform(None);
                        }
                        if let Some(ref ss_v) = self.ss_video {
                            let _ = ss_v.SetEffect(None);
                        }
                    }
                    if commit_now || had_underlay {
                        let _ = gpu.dcomp.Commit();
                    }
                }
                self.underlay = None;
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
                let target_offset_x = self.cover_offset_x;
                let target_offset_y = self.cover_offset_y;
                let dst_w = self.dst_w;
                let dst_h = self.dst_h;
                let scale_mode = self.scale_mode;
                let res = if let Some(ref mut st) = self.decode_sc {
                    unsafe {
                        if st.cover_offset_x != target_offset_x
                            || st.cover_offset_y != target_offset_y
                        {
                            let mut desc = D3D11_TEXTURE2D_DESC::default();
                            frame.texture.GetDesc(&mut desc);
                            let (src_rect, _) = compute_frame_layout(
                                &frame,
                                &desc,
                                dst_w,
                                dst_h,
                                scale_mode,
                                target_offset_x,
                                target_offset_y,
                                true,
                            );
                            let _ = st.swapchain.SetSourceRect(&src_rect);
                            st.cover_offset_x = target_offset_x;
                            st.cover_offset_y = target_offset_y;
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

}
