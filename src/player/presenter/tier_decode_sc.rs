use super::layout::compute_frame_layout;
use super::*;

/// `DXGI_MULTIPLANE_OVERLAY_YCbCr_FLAG_NOMINAL_RANGE` (Studio 16..235) = 0x1
const MPO_YCBCR_NOMINAL_RANGE: i32 = 0x1;
/// `DXGI_MULTIPLANE_OVERLAY_YCbCr_FLAG_BT709` = 0x2
const MPO_YCBCR_BT709: i32 = 0x2;


pub(super) struct DecodeSwapChainState {
    pub(super) surface_handle: HANDLE,
    pub(super) swapchain: IDXGIDecodeSwapChain,
    bound_tex_ptr: usize,
    pub(super) tex_w: u32,
    pub(super) tex_h: u32,
    pub(super) disp_w: u32,
    pub(super) disp_h: u32,
    pub(super) dst_w: u32,
    pub(super) dst_h: u32,
    pub(super) color_space: VideoColorSpace,
    pub(super) scale_mode: ScaleMode,
    pub(super) cover_offset_x: u8,
    pub(super) cover_offset_y: u8,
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


impl DirectCompPresenter {
    pub(super) fn can_try_decode_sc(&self, frame: &DecodedFrame, desc: &D3D11_TEXTURE2D_DESC) -> bool {
        // `IDXGIDecodeSwapChain::SetColorSpace` only supports BT.601/BT.709 8-bit YCbCr flags;
        // never route 10-bit P010 / BT.2020 HDR10 through Path A or colors will shift on other GPUs!
        !self.decode_sc_blocked
            && frame.is_hw_decode
            && (desc.BindFlags & D3D11_BIND_DECODER.0 as u32) != 0
            && desc.Format == DXGI_FORMAT_NV12
            && !frame.color_space.is_bt2020()
    }

    pub(super) fn record_path_a_rejection(&mut self, e: windows::core::Error, desc: &D3D11_TEXTURE2D_DESC) {
        self.last_mpo_fallback_reason = Some(format!(
            "Path A rejected: {e} (tex {}x{} fmt={:?} array={} bind=0x{:X})",
            desc.Width, desc.Height, desc.Format, desc.ArraySize, desc.BindFlags
        ));
        self.decode_sc = None;
        self.decode_sc_blocked = true;
    }

    pub(super) fn decode_sc_needs_rebuild(&self, frame: &DecodedFrame, desc: &D3D11_TEXTURE2D_DESC) -> bool {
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

    pub(super) fn present_decode_swapchain_now(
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
                    self.cover_offset_y,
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
                swapchain.SetColorSpace(DXGI_MULTIPLANE_OVERLAY_YCbCr_FLAGS(mpo_cs))?;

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

                self.displayed_slice = frame.slice_lease.clone();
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
                    cover_offset_y: self.cover_offset_y,
                });
                return Ok(());
            }
        }

        let target_offset_x = self.cover_offset_x;
        let target_offset_y = self.cover_offset_y;
        let dst_w = self.dst_w;
        let dst_h = self.dst_h;
        let scale_mode = self.scale_mode;
        if let Some(ref mut st) = self.decode_sc {
            unsafe {
                if st.cover_offset_x != target_offset_x || st.cover_offset_y != target_offset_y {
                    let (src_rect, _) = compute_frame_layout(
                        frame,
                        desc,
                        dst_w,
                        dst_h,
                        scale_mode,
                        target_offset_x,
                        target_offset_y,
                        true,
                    );
                    st.swapchain.SetSourceRect(&src_rect)?;
                    st.cover_offset_x = target_offset_x;
                    st.cover_offset_y = target_offset_y;
                }
                st.swapchain
                    .PresentBuffer(frame.subresource_index, 0, DXGI_PRESENT(0))
                    .ok()?;
                self.displayed_slice = frame.slice_lease.clone();
            }
        }
        Ok(())
    }

}
