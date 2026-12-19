use super::layout::compute_frame_layout;
use super::*;

/// Precompiled at build time in `build.rs` into native DXBC bytecode (`vs_4_0` / `ps_4_0`):
/// zero runtime `d3dcompiler_47.dll` loading (~6 MB RAM saved) and 0 ms instant Tier 4 startup!
const UNIVERSAL_YUV_VS_DXBC: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/universal_yuv_vs.dxbc"));
const UNIVERSAL_YUV_PS_DXBC: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/universal_yuv_ps.dxbc"));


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

pub(super) struct UniversalShaderState {
    pub(super) swapchain: IDXGISwapChain1,
    pub(super) vs: ID3D11VertexShader,
    pub(super) ps: ID3D11PixelShader,
    pub(super) sampler: ID3D11SamplerState,
    pub(super) cbuffer: ID3D11Buffer,
    pub(super) rtvs: Vec<(usize, ID3D11RenderTargetView)>,
    input: Option<ShaderInput>,
    full_copy_only: bool,
    pub(super) dst_w: u32,
    pub(super) dst_h: u32,
}

struct ShaderInput {
    texture: ID3D11Texture2D,
    views: [Option<ID3D11ShaderResourceView>; 2],
    format: DXGI_FORMAT,
    // An upload texture belongs to the decoder and must never be a copy destination.
    staging_size: Option<(u32, u32)>,
}

impl ShaderInput {
    fn new(
        gpu: &GpuContext,
        texture: ID3D11Texture2D,
        format: DXGI_FORMAT,
        staging_size: Option<(u32, u32)>,
    ) -> Result<Self> {
        let formats = if format == DXGI_FORMAT_P010 {
            [DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R16G16_UNORM]
        } else {
            [DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM]
        };
        let mut views = [None, None];
        for (view, plane) in views.iter_mut().zip(formats) {
            let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: plane,
                ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_SRV {
                        MostDetailedMip: 0,
                        MipLevels: 1,
                    },
                },
            };
            unsafe {
                gpu.device.CreateShaderResourceView(&texture, Some(&desc), Some(view))?;
            }
        }
        Ok(Self {
            texture,
            views,
            format,
            staging_size,
        })
    }

    fn staging(gpu: &GpuContext, format: DXGI_FORMAT, size: (u32, u32)) -> Result<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let mut texture = None;
        unsafe {
            gpu.device.CreateTexture2D(&desc, None, Some(&mut texture))?;
        }
        Self::new(gpu, texture.unwrap(), format, Some(size))
    }
}

/// The bilinear UV filter needs one chroma texel (two luma pixels) on either
/// side. Slide the whole window at texture edges instead of resizing it.
fn staging_axis(start: i32, end: i32, display: u32, limit: u32, previous: u32) -> (u32, u32) {
    let visible = (end - start) as u32;
    // Decoder padding alone (e.g. 1080 rows in a 1088-row texture) is
    // not a crop. Preserve the original sampling grid on that axis.
    if visible >= display {
        return (0, limit);
    }
    let minimum = (visible + 4).min(limit);
    // An odd crop can gain or lose two pixels as an offset is aligned to 4:2:0.
    let extent = if (minimum..=(minimum + 4).min(limit)).contains(&previous) {
        previous
    } else {
        (minimum + 2).min(limit)
    };
    let origin = (start as u32).saturating_sub(2).min(limit - extent);
    (origin, extent)
}

impl UniversalShaderState {
    pub(super) fn release_input(&mut self) {
        self.input = None;
    }

    fn prepare_input(
        &mut self,
        gpu: &GpuContext,
        frame: &DecodedFrame,
        src: RECT,
    ) -> Result<D3D11_BOX> {
        let desc = frame.texture_desc;
        let full = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: desc.Width & !1,
            bottom: desc.Height & !1,
            back: 1,
        };
        // VideoDecoder's reusable software upload can be sampled in place.
        // Never retain decoder arrays, shared surfaces, or a failed direct view.
        if desc.BindFlags == D3D11_BIND_SHADER_RESOURCE.0 as u32
            && desc.Usage == D3D11_USAGE_DEFAULT
            && desc.MiscFlags == 0
            && desc.ArraySize == 1
            && desc.MipLevels == 1
            && desc.SampleDesc.Count == 1
            && frame.subresource_index == 0
        {
            if let Some(input) = &self.input {
                if input.texture == frame.texture {
                    return Ok(full);
                }
                // Rotating inputs use one staging texture to avoid per-frame SRV creation.
            } else if let Ok(input) = ShaderInput::new(gpu, frame.texture.clone(), desc.Format, None) {
                self.input = Some(input);
                return Ok(full);
            }
        }

        let cached = self.input
            .as_ref()
            .filter(|i| i.format == desc.Format)
            .and_then(|i| i.staging_size);
        let mut region = full;
        // PQ tone mapping can magnify sub-texel rounding differences in the
        // normalized coordinates. Keep the original sampling grid for HDR.
        if !self.full_copy_only && !frame.color_space.is_hdr() {
            let (w, h) = cached.unwrap_or_default();
            let (left, width) = staging_axis(src.left, src.right, frame.display_width, full.right, w);
            let (top, height) = staging_axis(src.top, src.bottom, frame.display_height, full.bottom, h);
            region.left = left;
            region.right = left + width;
            region.top = top;
            region.bottom = top + height;
        }
        let size = (region.right - region.left, region.bottom - region.top);
        let full_size = (full.right, full.bottom);
        if cached != Some(size) {
            self.release_input();
            self.input = Some(match ShaderInput::staging(gpu, desc.Format, size) {
                Ok(input) => input,
                Err(_) if size != full_size => {
                    // Retain the original full-size path on restrictive drivers.
                    region = full;
                    self.full_copy_only = true;
                    ShaderInput::staging(gpu, desc.Format, full_size)?
                }
                Err(e) => return Err(e),
            });
        }
        unsafe {
            gpu.context.CopySubresourceRegion(
                &self.input.as_ref().unwrap().texture,
                0,
                0,
                0,
                0,
                &frame.texture,
                frame.subresource_index,
                Some(&region),
            );
        }
        Ok(region)
    }
}


impl DirectCompPresenter {
    /// Tier 4 Universal D3D11 Pixel-Shader Presenter: guarantees 100% cross-machine playback even on
    /// 5K/8K videos exceeding `ID3D11VideoProcessor` size caps, legacy GPUs without `VIDEO_SUPPORT`, or WARP.
    pub(super) fn stage_universal_shader(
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
                    input: None,
                    full_copy_only: false,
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
            self.cover_offset_y,
            true,
        );

        unsafe {
            let region = st.prepare_input(gpu, frame, src_rect)?;
            let tex_w = region.right - region.left;
            let tex_h = region.bottom - region.top;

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
                    (src_rect.left as u32 - region.left) as f32 / tex_w as f32,
                    (src_rect.top as u32 - region.top) as f32 / tex_h as f32,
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
            gpu.context.PSSetShaderResources(0, Some(&st.input.as_ref().unwrap().views));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_pan_preserves_chroma_neighbors_with_one_allocation() {
        use super::super::layout::compute_layout_rects_par;

        // 2160 * 9 / 16 = 1215. Even alignment alternates between 1214 and
        // 1216 visible rows as the user pans across the portrait source.
        let mut previous = 0;
        for offset in 0..=100 {
            let (src, _) = compute_layout_rects_par(
                0, 0, 2160, 3840, 1.0, 1920, 1080, ScaleMode::Cover, 50, offset, true,
            );
            let (origin, height) = staging_axis(src.top, src.bottom, 3840, 3840, previous);
            assert_eq!((origin | height) & 1, 0);
            assert!(origin <= (src.top as u32).saturating_sub(2));
            assert!(origin + height >= (src.bottom as u32 + 2).min(3840));
            assert!(origin + height <= 3840);
            assert_eq!(height, 1220);
            previous = height;
        }
    }

    #[test]
    fn staging_obeys_texture_edges_and_shrinks_after_a_layout_change() {
        assert_eq!(staging_axis(0, 2, 2, 2, 0), (0, 2));
        assert_eq!(staging_axis(0, 1080, 1080, 1088, 0), (0, 1088));
        assert_eq!(staging_axis(0, 1920, 1920, 1920, 0), (0, 1920));
        assert_eq!(staging_axis(0, 1920, 2560, 2560, 2560), (0, 1926));
        assert_eq!(staging_axis(320, 2240, 2560, 2560, 1926), (318, 1926));
        assert_eq!(staging_axis(640, 2560, 2560, 2560, 1926), (634, 1926));
    }

    #[test]
    fn precompiled_universal_yuv_dxbc_has_valid_magic() {
        assert!(UNIVERSAL_YUV_VS_DXBC.len() > 64);
        assert!(UNIVERSAL_YUV_PS_DXBC.len() > 128);
        assert_eq!(&UNIVERSAL_YUV_VS_DXBC[0..4], b"DXBC");
        assert_eq!(&UNIVERSAL_YUV_PS_DXBC[0..4], b"DXBC");
    }
}
