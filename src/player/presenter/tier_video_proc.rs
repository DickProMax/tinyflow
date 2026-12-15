use super::layout::compute_frame_layout;
use super::*;

pub(super) struct VideoProcessorState {
    pub(super) swapchain: IDXGISwapChain1,
    pub(super) video_device: ID3D11VideoDevice,
    pub(super) video_context: ID3D11VideoContext,
    pub(super) enumerator: ID3D11VideoProcessorEnumerator,
    pub(super) processor: ID3D11VideoProcessor,
    /// Cached `ID3D11VideoProcessorOutputView` per flip-chain backbuffer pointer (`BufferCount = 2`).
    pub(super) out_views: Vec<(usize, ID3D11VideoProcessorOutputView)>,
    /// Cached `ID3D11VideoProcessorInputView` per DPB `subresource_index` on `cached_in_tex_ptr`
    /// — eliminates 60 kernel/UMD view allocations per second during 4K 60fps playback!
    pub(super) cached_in_tex_ptr: usize,
    pub(super) in_views: Vec<(u32, ID3D11VideoProcessorInputView)>,
    pub(super) last_cs: Option<VideoColorSpace>,
    pub(super) last_src: Option<RECT>,
    pub(super) last_dst: Option<RECT>,
    pub(super) in_w: u32,
    pub(super) in_h: u32,
    pub(super) dst_w: u32,
    pub(super) dst_h: u32,
}


impl DirectCompPresenter {
    /// Stages `frame` via hardware `ID3D11VideoProcessorBlt` with cached Input & Output Views.
    /// Returns `Ok(true)` if rebuilt & already presented atomically, or `Ok(false)` if staged in backbuffer 0.
    pub(super) fn stage_video_processor(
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
            self.cover_offset_y,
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

}
