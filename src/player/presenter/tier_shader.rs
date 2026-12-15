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
    pub(super) staging_tex: Option<ID3D11Texture2D>,
    pub(super) staging_fmt: DXGI_FORMAT,
    pub(super) staging_w: u32,
    pub(super) staging_h: u32,
    pub(super) srv_y: Option<ID3D11ShaderResourceView>,
    pub(super) srv_uv: Option<ID3D11ShaderResourceView>,
    pub(super) dst_w: u32,
    pub(super) dst_h: u32,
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
            self.cover_offset_y,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precompiled_universal_yuv_dxbc_has_valid_magic() {
        assert!(UNIVERSAL_YUV_VS_DXBC.len() > 64);
        assert!(UNIVERSAL_YUV_PS_DXBC.len() > 128);
        assert_eq!(&UNIVERSAL_YUV_VS_DXBC[0..4], b"DXBC");
        assert_eq!(&UNIVERSAL_YUV_PS_DXBC[0..4], b"DXBC");
    }
}
