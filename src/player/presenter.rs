use std::time::{Duration, Instant};

use windows::core::{Interface, Result};
use windows::Win32::Foundation::{CloseHandle, HANDLE, POINT, RECT};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoContext1, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, D3D11_BIND_DECODER, D3D11_BOX,
    D3D11_TEXTURE2D_DESC, D3D11_VIDEO_COLOR, D3D11_VIDEO_COLOR_RGBA,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11_TEX2D_VPIV,
    D3D11_TEX2D_VPOV,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateSurfaceHandle, IDCompositionEffectGroup, IDCompositionScaleTransform,
    IDCompositionSurface, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
    DXGI_COLOR_SPACE_TYPE, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12,
    DXGI_FORMAT_P010, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDecodeSwapChain, IDXGIFactory2, IDXGIFactoryMedia, IDXGIResource, IDXGISwapChain1,
    IDXGISwapChain3, DXGI_DECODE_SWAP_CHAIN_DESC, DXGI_PRESENT, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG_FULLSCREEN_VIDEO, DXGI_SWAP_CHAIN_FLAG_YUV_VIDEO,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};

use crate::config::ScaleMode;
use super::decoder::{DecodedFrame, VideoColorSpace};
use super::gpu::GpuContext;
use super::RenderPath;

const COMPOSITIONOBJECT_ALL_ACCESS: u32 = 0x0003;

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
    scale_mode: ScaleMode,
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

struct BgraDirectState {
    swapchain: IDXGISwapChain1,
    _scale: IDCompositionScaleTransform,
    crop_w: u32,
    crop_h: u32,
    dst_w: u32,
    dst_h: u32,
    scale_mode: ScaleMode,
}

struct VideoProcessorState {
    swapchain: IDXGISwapChain1,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    /// Cached `ID3D11VideoProcessorOutputView` per flip-chain backbuffer pointer (BufferCount = 2).
    out_views: Vec<(usize, windows::Win32::Graphics::Direct3D11::ID3D11VideoProcessorOutputView)>,
    last_in_cs: Option<DXGI_COLOR_SPACE_TYPE>,
    last_src: Option<RECT>,
    last_dst: Option<RECT>,
    in_w: u32,
    in_h: u32,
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

/// 3-Tier DirectComposition presenter + zero-shader dim overlay + accurate color space mapping:
/// - Tier 1 (Path A): Zero-copy NV12/P010 IDXGIDecodeSwapChain -> MPO hardware overlay.
/// - Tier 2 (Path B): Native NV12/P010 Flip Composition SwapChain + CopySubresourceRegion + DComp
///   hardware scaling + IDXGISwapChain3::SetColorSpace1 -> MPO hardware overlay.
/// - Tier 3 (Path C): Hardware ID3D11VideoProcessorBlt + VideoProcessorSetStreamColorSpace1.
pub struct DirectCompPresenter {
    _target: IDCompositionTarget,
    root_visual: IDCompositionVisual,
    visual: IDCompositionVisual,
    dim_visual: IDCompositionVisual,
    dst_w: u32,
    dst_h: u32,
    scale_mode: ScaleMode,
    dim_percent: u8,
    pending_fade_in: bool,
    fade_started_at: Option<Instant>,
    fade_effect: Option<IDCompositionEffectGroup>,
    decode_sc: Option<DecodeSwapChainState>,
    decode_sc_blocked: bool,
    nv12_direct: Option<Nv12DirectState>,
    nv12_direct_blocked: bool,
    bgra_direct: Option<BgraDirectState>,
    vp_state: Option<VideoProcessorState>,
    dim_state: Option<DimOverlayState>,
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
                dim_percent: 0,
                pending_fade_in: true,
                fade_started_at: None,
                fade_effect: None,
                decode_sc: None,
                decode_sc_blocked: false,
                nv12_direct: None,
                nv12_direct_blocked: false,
                bgra_direct: None,
                vp_state: None,
                dim_state: None,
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
            self.bgra_direct = None;
            if mode != ScaleMode::Contain {
                self.nv12_direct_blocked = false;
            }
        }
    }

    /// Re-enables Path A / Path B zero-copy MPO probing when switching to a new video so a
    /// single unsupported clip cannot permanently downgrade subsequent H.264/HEVC clips to Path C.
    pub fn reset_mpo_blocks(&mut self) {
        self.decode_sc_blocked = false;
        self.nv12_direct_blocked = false;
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
            self.bgra_direct = None;
            self.vp_state = None;
            self.update_dim_overlay(gpu);
        }
    }

    pub fn active_path(&self) -> RenderPath {
        self.active_path
    }

    /// Arms a 250ms hardware-composited DWM cubic ease-out fade-in on the next presented frame.
    /// Automatically detaches the effect group after 320ms so pure zero-shader MPO resumes.
    pub fn request_fade_in(&mut self) {
        self.pending_fade_in = true;
    }

    /// Drops all swapchain / video processor GPU buffers (used during Hibernate).
    pub fn release_surfaces(&mut self, gpu: &GpuContext) {
        self.decode_sc = None;
        self.nv12_direct = None;
        self.bgra_direct = None;
        self.vp_state = None;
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

    /// Arms or detaches the hardware DWM opacity fade-in (0% CPU).
    /// When `commit_now` is false, the caller commits atomically alongside newly attached frame-0
    /// swapchain content so DWM never renders an empty/black buffer.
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
                // Premultiplied black: R=0, G=0, B=0, A=alpha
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

        // Tier 1 (Path A): Zero-copy NV12/P010 DecodeSwapChain -> MPO (DPB decoder array).
        let can_try_decode_sc = !self.decode_sc_blocked
            && frame.is_hw_decode
            && (desc.BindFlags & D3D11_BIND_DECODER.0 as u32) != 0
            && (desc.Format == DXGI_FORMAT_NV12 || desc.Format == DXGI_FORMAT_P010);

        if can_try_decode_sc {
            match self.present_decode_swapchain(gpu, frame, &desc) {
                Ok(()) => {
                    self.active_path = RenderPath::DecodeSwapChainMpo;
                    self.sync_fade_animation(gpu, true);
                    return Ok(());
                }
                Err(e) => {
                    self.last_mpo_fallback_reason = Some(format!(
                        "Path A rejected: {e} (tex {}x{} fmt={:?} array={} bind=0x{:X})",
                        desc.Width, desc.Height, desc.Format, desc.ArraySize, desc.BindFlags
                    ));
                    self.decode_sc = None;
                    self.decode_sc_blocked = true;
                }
            }
        }

        // Tier 2 (Path B): Native NV12/P010 Flip Composition SwapChain + CopySubresourceRegion + DComp
        // hardware scaling + accurate YCbCr ColorSpace -> MPO hardware overlay!
        let can_try_nv12_direct = !self.nv12_direct_blocked
            && (desc.Format == DXGI_FORMAT_NV12 || desc.Format == DXGI_FORMAT_P010)
            && self.scale_mode != ScaleMode::Contain;

        if can_try_nv12_direct {
            match self.present_nv12_direct(gpu, frame, &desc) {
                Ok(()) => {
                    self.active_path = RenderPath::Nv12DirectMpo;
                    self.last_mpo_fallback_reason = None;
                    self.sync_fade_animation(gpu, true);
                    return Ok(());
                }
                Err(e) => {
                    self.last_mpo_fallback_reason = Some(format!(
                        "Path B NV12/P010 MPO rejected: {e} (tex {}x{} fmt={:?} bind=0x{:X})",
                        desc.Width, desc.Height, desc.Format, desc.BindFlags
                    ));
                    self.nv12_direct = None;
                    self.nv12_direct_blocked = true;
                }
            }
        }

        // Direct BGRA Flip Composition path for WIC GIF/WebP & QuickTime RGB32 MOV fallback:
        // zero shaders, zero VideoProcessorInputView format rejections, works on 100% of GPUs!
        if desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM {
            self.present_bgra_direct(gpu, frame, &desc)?;
            self.active_path = RenderPath::Nv12DirectMpo;
            self.last_mpo_fallback_reason = None;
            self.sync_fade_animation(gpu, true);
            return Ok(());
        }

        // Tier 3 (Path C): Hardware D3D11 VideoProcessorBlt -> BGRA Flip Composition SwapChain.
        self.present_video_processor(gpu, frame, &desc)?;
        self.active_path = RenderPath::VideoProcessorBlt;
        self.sync_fade_animation(gpu, true);
        Ok(())
    }

    fn present_decode_swapchain(
        &mut self,
        gpu: &GpuContext,
        frame: &DecodedFrame,
        desc: &D3D11_TEXTURE2D_DESC,
    ) -> Result<()> {
        let raw_ptr = frame.texture.as_raw() as usize;
        let needs_rebuild = match &self.decode_sc {
            None => true,
            Some(st) => {
                st.bound_tex_ptr != raw_ptr
                    || st.tex_w != desc.Width
                    || st.tex_h != desc.Height
                    || st.disp_w != frame.display_width
                    || st.disp_h != frame.display_height
                    || st.dst_w != self.dst_w
                    || st.dst_h != self.dst_h
                    || st.scale_mode != self.scale_mode
            }
        };

        if needs_rebuild {
            self.decode_sc = None;
            self.nv12_direct = None;
            self.bgra_direct = None;
            self.vp_state = None;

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
                    true,
                );

                swapchain.SetSourceRect(&src_rect)?;
                swapchain.SetTargetRect(&dst_rect)?;
                swapchain.SetDestSize(self.dst_w, self.dst_h)?;

                // Publish frame 0 BEFORE attaching to the DComp visual tree (zero black flash).
                swapchain
                    .PresentBuffer(frame.subresource_index, 0, DXGI_PRESENT(0))
                    .ok()?;

                let dcomp_surface = gpu.dcomp.CreateSurfaceFromHandle(surface_handle)?;
                self.visual.SetContent(&dcomp_surface)?;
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
                    scale_mode: self.scale_mode,
                });
                return Ok(());
            }
        }

        if let Some(ref st) = self.decode_sc {
            unsafe {
                st.swapchain
                    .PresentBuffer(frame.subresource_index, 0, DXGI_PRESENT(0))
                    .ok()?;
            }
        }
        Ok(())
    }

    fn present_nv12_direct(
        &mut self,
        gpu: &GpuContext,
        frame: &DecodedFrame,
        desc: &D3D11_TEXTURE2D_DESC,
    ) -> Result<()> {
        let (src_rect, dst_rect) = compute_frame_layout(
            frame,
            desc,
            self.dst_w,
            self.dst_h,
            self.scale_mode,
            true,
        );
        let crop_w = ((src_rect.right - src_rect.left) as u32).max(2);
        let crop_h = ((src_rect.bottom - src_rect.top) as u32).max(2);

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
            self.bgra_direct = None;
            self.vp_state = None;

            unsafe {
                let surface_guard = SurfaceHandleGuard(
                    DCompositionCreateSurfaceHandle(COMPOSITIONOBJECT_ALL_ACCESS, None)?,
                );
                let surface_handle = surface_guard.0;
                let factory_media: IDXGIFactoryMedia = gpu.factory.cast()?;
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
                    Flags: (DXGI_SWAP_CHAIN_FLAG_YUV_VIDEO.0
                        | DXGI_SWAP_CHAIN_FLAG_FULLSCREEN_VIDEO.0)
                        as u32,
                };
                let swapchain = factory_media.CreateSwapChainForCompositionSurfaceHandle(
                    &gpu.device,
                    surface_handle,
                    &sc_desc,
                    None,
                )?;

                // Explicitly declare accurate YCbCr color space (BT.709 / BT.601 / HDR10 BT.2020)
                // so DWM / MPO never washes out blacks or misinterprets HDR/Studio range.
                if let Ok(sc3) = swapchain.cast::<IDXGISwapChain3>() {
                    let _ = sc3.SetColorSpace1(frame.color_space.to_dxgi_ycbcr());
                }

                // Copy & present frame 0 BEFORE attaching swapchain to DComp (eliminates black/green YUV flash!).
                let backbuffer: ID3D11Texture2D = swapchain.GetBuffer(0)?;
                let src_box = D3D11_BOX {
                    left: src_rect.left as u32,
                    top: src_rect.top as u32,
                    front: 0,
                    right: src_rect.right as u32,
                    bottom: src_rect.bottom as u32,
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

                self.visual.SetOffsetX2(dst_rect.left as f32)?;
                self.visual.SetOffsetY2(dst_rect.top as f32)?;
                self.visual.SetTransform(&scale)?;
                self.visual.SetContent(&dcomp_surface)?;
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
                return Ok(());
            }
        }

        let st = self.nv12_direct.as_ref().unwrap();
        unsafe {
            let backbuffer: ID3D11Texture2D = st.swapchain.GetBuffer(0)?;
            let src_box = D3D11_BOX {
                left: src_rect.left as u32,
                top: src_rect.top as u32,
                front: 0,
                right: src_rect.right as u32,
                bottom: src_rect.bottom as u32,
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
            // DirectComposition flip-model is always VSync'd by DWM; SyncInterval 0 avoids VBlank hangs on lid-close/DRR.
            st.swapchain.Present(0, DXGI_PRESENT(0)).ok()?;
        }
        Ok(())
    }

    fn present_bgra_direct(
        &mut self,
        gpu: &GpuContext,
        frame: &DecodedFrame,
        desc: &D3D11_TEXTURE2D_DESC,
    ) -> Result<()> {
        let (src_rect, dst_rect) = compute_frame_layout(
            frame,
            desc,
            self.dst_w,
            self.dst_h,
            self.scale_mode,
            false,
        );
        let crop_w = ((src_rect.right - src_rect.left) as u32).max(2);
        let crop_h = ((src_rect.bottom - src_rect.top) as u32).max(2);

        let needs_rebuild = match &self.bgra_direct {
            None => true,
            Some(st) => {
                st.crop_w != crop_w
                    || st.crop_h != crop_h
                    || st.dst_w != self.dst_w
                    || st.dst_h != self.dst_h
                    || st.scale_mode != self.scale_mode
            }
        };

        if needs_rebuild {
            self.decode_sc = None;
            self.nv12_direct = None;
            self.bgra_direct = None;
            self.vp_state = None;

            unsafe {
                let factory2: IDXGIFactory2 = gpu.factory.cast()?;
                let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
                    Width: crop_w,
                    Height: crop_h,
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

                let backbuffer: ID3D11Texture2D = swapchain.GetBuffer(0)?;
                let src_box = D3D11_BOX {
                    left: src_rect.left as u32,
                    top: src_rect.top as u32,
                    front: 0,
                    right: src_rect.right as u32,
                    bottom: src_rect.bottom as u32,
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

                let scale = gpu.dcomp.CreateScaleTransform()?;
                let sx = (dst_rect.right - dst_rect.left) as f32 / crop_w as f32;
                let sy = (dst_rect.bottom - dst_rect.top) as f32 / crop_h as f32;
                scale.SetScaleX2(sx)?;
                scale.SetScaleY2(sy)?;

                self.visual.SetOffsetX2(dst_rect.left as f32)?;
                self.visual.SetOffsetY2(dst_rect.top as f32)?;
                self.visual.SetTransform(&scale)?;
                self.visual.SetContent(&swapchain)?;
                self.sync_fade_animation(gpu, false);
                gpu.dcomp.Commit()?;

                self.bgra_direct = Some(BgraDirectState {
                    swapchain,
                    _scale: scale,
                    crop_w,
                    crop_h,
                    dst_w: self.dst_w,
                    dst_h: self.dst_h,
                    scale_mode: self.scale_mode,
                });
                return Ok(());
            }
        }

        let st = self.bgra_direct.as_ref().unwrap();
        unsafe {
            let backbuffer: ID3D11Texture2D = st.swapchain.GetBuffer(0)?;
            let src_box = D3D11_BOX {
                left: src_rect.left as u32,
                top: src_rect.top as u32,
                front: 0,
                right: src_rect.right as u32,
                bottom: src_rect.bottom as u32,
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
            st.swapchain.Present(0, DXGI_PRESENT(0)).ok()?;
        }
        Ok(())
    }

    fn present_video_processor(
        &mut self,
        gpu: &GpuContext,
        frame: &DecodedFrame,
        desc: &D3D11_TEXTURE2D_DESC,
    ) -> Result<()> {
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
            self.bgra_direct = None;
            self.vp_state = None;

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
                    last_in_cs: None,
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
            false,
        );
        let out_rect = RECT {
            left: 0,
            top: 0,
            right: self.dst_w as i32,
            bottom: self.dst_h as i32,
        };

        unsafe {
            // Configure exact input/output color space only when changed:
            // - NV12 / P010 streams use their exact YCbCr matrix (including HDR10/HLG BT.2020 tone mapping)
            // - RGB32 / BGRA streams (e.g. QuickTime RGB/PNG/ProRes MOV fallback) MUST declare RGB input!
            let input_dxgi_cs = if desc.Format == DXGI_FORMAT_NV12 || desc.Format == DXGI_FORMAT_P010
            {
                frame.color_space.to_dxgi_ycbcr()
            } else {
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
            };
            if st.last_in_cs != Some(input_dxgi_cs) {
                if let Ok(vc1) = st.video_context.cast::<ID3D11VideoContext1>() {
                    vc1.VideoProcessorSetStreamColorSpace1(&st.processor, 0, input_dxgi_cs);
                    vc1.VideoProcessorSetOutputColorSpace1(
                        &st.processor,
                        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                    );
                }
                st.last_in_cs = Some(input_dxgi_cs);
            }

            let backbuffer: ID3D11Texture2D = st.swapchain.GetBuffer(0)?;
            let bb_ptr = backbuffer.as_raw() as usize;
            let out_view = if let Some((_, existing)) = st.out_views.iter().find(|(p, _)| *p == bb_ptr) {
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
            let mut in_view = None;
            st.video_device.CreateVideoProcessorInputView(
                &frame.texture,
                &st.enumerator,
                &in_desc,
                Some(&mut in_view),
            )?;
            let in_view = in_view.unwrap();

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

            st.swapchain.Present(0, DXGI_PRESENT(0)).ok()?;

            // Attach & commit to DComp ONLY AFTER frame 0 has been blitted & presented (zero black flash!).
            if needs_rebuild {
                self.visual.SetContent(&st.swapchain)?;
            }
        }

        if needs_rebuild {
            self.sync_fade_animation(gpu, false);
            unsafe {
                gpu.dcomp.Commit()?;
            }
        }

        Ok(())
    }
}

fn compute_frame_layout(
    frame: &DecodedFrame,
    desc: &D3D11_TEXTURE2D_DESC,
    dst_w: u32,
    dst_h: u32,
    mode: ScaleMode,
    even_align: bool,
) -> (RECT, RECT) {
    let ox = frame.display_offset_x.min(desc.Width.saturating_sub(2));
    let oy = frame.display_offset_y.min(desc.Height.saturating_sub(2));
    let sw = frame.display_width.min(desc.Width.saturating_sub(ox)).max(2);
    let sh = frame.display_height.min(desc.Height.saturating_sub(oy)).max(2);
    let par = (frame.par_num.max(1) as f64) / (frame.par_den.max(1) as f64);
    compute_layout_rects_par(ox, oy, sw, sh, par, dst_w, dst_h, mode, even_align)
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
                let left = ox + ((src_w as i32 - crop_w) / 2).max(0);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_crops_wide_video_to_16_9_and_even_aligns() {
        let (src, dst) = compute_layout_rects_par(0, 0, 2560, 1080, 1.0, 1920, 1080, ScaleMode::Cover, true);
        assert_eq!(dst.left, 0);
        assert_eq!(dst.top, 0);
        assert_eq!(dst.right, 1920);
        assert_eq!(dst.bottom, 1080);
        assert_eq!(src.left % 2, 0);
        assert_eq!(src.right % 2, 0);
        assert_eq!(src.right - src.left, 1920);
    }

    #[test]
    fn contain_letterboxes_cleanly() {
        let (src, dst) = compute_layout_rects_par(0, 0, 1920, 1080, 1.0, 1920, 1200, ScaleMode::Contain, true);
        assert_eq!(src.right - src.left, 1920);
        assert_eq!(dst.top, 60);
        assert_eq!(dst.bottom, 1140);
    }

    #[test]
    fn non_square_par_maps_anamorphic_hdv_cleanly() {
        // 1440x1080 with PAR 4:3 has true display aspect ratio 16:9 -> fills 1920x1080 with 0 crop!
        let (src, dst) = compute_layout_rects_par(
            0,
            0,
            1440,
            1080,
            4.0 / 3.0,
            1920,
            1080,
            ScaleMode::Cover,
            true,
        );
        assert_eq!(src.left, 0);
        assert_eq!(src.right, 1440);
        assert_eq!(src.top, 0);
        assert_eq!(src.bottom, 1080);
        assert_eq!(dst.right, 1920);
        assert_eq!(dst.bottom, 1080);
    }
}
