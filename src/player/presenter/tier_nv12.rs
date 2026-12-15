use super::layout::compute_frame_layout;
use super::*;

pub(super) struct Nv12DirectState {
    pub(super) surface_handle: HANDLE,
    pub(super) swapchain: IDXGISwapChain1,
    pub(super) _scale: IDCompositionScaleTransform,
    pub(super) fmt: DXGI_FORMAT,
    pub(super) color_space: VideoColorSpace,
    pub(super) crop_w: u32,
    pub(super) crop_h: u32,
    pub(super) dst_w: u32,
    pub(super) dst_h: u32,
    pub(super) scale_mode: ScaleMode,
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


impl DirectCompPresenter {
    pub(super) fn can_use_nv12_direct(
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
    pub(super) fn record_path_b_rejection(&mut self, e: windows::core::Error, desc: &D3D11_TEXTURE2D_DESC) {
        self.last_mpo_fallback_reason = Some(format!(
            "Path B NV12/P010 MPO rejected: {e} (tex {}x{} fmt={:?} bind=0x{:X})",
            desc.Width, desc.Height, desc.Format, desc.BindFlags
        ));
        self.nv12_direct = None;
        self.nv12_direct_blocked = true;
    }

    /// Stages `frame` into the Path B NV12/P010 composition swapchain backbuffer.
    /// Returns `Ok(true)` if rebuilt & already presented atomically, or `Ok(false)` if staged in backbuffer 0.
    pub(super) fn stage_nv12_direct(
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
            self.cover_offset_y,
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

}
