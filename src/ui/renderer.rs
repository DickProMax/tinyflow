use std::collections::HashMap;

use windows::core::{HSTRING, Interface, Result};
use crate::i18n::Lang;
use windows::Win32::Foundation::{BOOL, HWND};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BEZIER_SEGMENT, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_HOLLOW,
    D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F,
    D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
    ID2D1LinearGradientBrush, ID2D1RenderTarget, ID2D1SolidColorBrush,
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_EXTEND_MODE_CLAMP, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_GAMMA_2_2,
    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
    D2D1_LAYER_OPTIONS1_NONE, D2D1_LAYER_PARAMETERS1, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_ROUNDED_RECT, D2D1_UNIT_MODE_DIPS,
};
use windows::Foundation::Numerics::Matrix3x2;
use super::theme::ThemePalette;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteFontCollection, IDWriteTextFormat,
    IDWriteTypography, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_FEATURE,
    DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_RANGE, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, IDXGIAdapter, IDXGIAdapter1, IDXGIDevice, IDXGIFactory2, IDXGIFactory6,
    IDXGISurface, IDXGISwapChain1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS,
    DXGI_GPU_PREFERENCE_MINIMUM_POWER, DXGI_PRESENT, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};

/// On-demand Direct2D + DirectWrite + DirectComposition renderer with per-pixel alpha
/// so Windows 11 Mica shines cleanly through the window background.
pub struct D2DRenderer {
    _d3d: ID3D11Device,
    d2d_factory: ID2D1Factory1,
    _d2d_device: ID2D1Device,
    pub dc: ID2D1DeviceContext,
    dcomp: IDCompositionDevice,
    _target: IDCompositionTarget,
    visual: IDCompositionVisual,
    swapchain: IDXGISwapChain1,
    target_bmp: Option<ID2D1Bitmap1>,
    brush: ID2D1SolidColorBrush,
    dwrite: IDWriteFactory,
    tabular_typo: Option<IDWriteTypography>,
    pub font_display: IDWriteTextFormat,
    pub font_title: IDWriteTextFormat,
    pub font_heading: IDWriteTextFormat,
    pub font_body: IDWriteTextFormat,
    pub font_body_semi: IDWriteTextFormat,
    pub font_small: IDWriteTextFormat,
    pub font_tooltip: IDWriteTextFormat,
    pub font_caption: IDWriteTextFormat,
    pub font_icon: IDWriteTextFormat,
    pub font_icon_sm: IDWriteTextFormat,
    pub font_icon_caption: IDWriteTextFormat,
    bitmaps: HashMap<String, ID2D1Bitmap1>,
    pub width_px: u32,
    pub height_px: u32,
    pub dpi: f32,
}

impl D2DRenderer {
    pub fn new(hwnd: HWND, width_px: u32, height_px: u32, dpi: f32, lang: Lang) -> Result<Self> {
        unsafe {
            // Prefer lowest-power iGPU so opening Settings never wakes a hybrid laptop's dGPU.
            let factory6: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let mut low_power_adapter: Option<IDXGIAdapter> = None;
            for i in 0..8u32 {
                let Ok(a1) =
                    factory6.EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, DXGI_GPU_PREFERENCE_MINIMUM_POWER)
                else {
                    break;
                };
                if let Ok(desc) = a1.GetDesc1() {
                    if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) == 0 {
                        low_power_adapter = a1.cast::<IDXGIAdapter>().ok();
                        break;
                    }
                }
            }

            let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
            let mut d3d = None;
            let hr = if low_power_adapter.is_some() {
                D3D11CreateDevice(
                    low_power_adapter.as_ref(),
                    D3D_DRIVER_TYPE_UNKNOWN,
                    None,
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut d3d),
                    None,
                    None,
                )
            } else {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    None,
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut d3d),
                    None,
                    None,
                )
            };
            if hr.is_err() {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_WARP,
                    None,
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut d3d),
                    None,
                    None,
                )?;
            }
            let d3d = d3d.unwrap();
            let dxgi_device: IDXGIDevice = d3d.cast()?;

            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d_device = d2d_factory.CreateDevice(&dxgi_device)?;
            let dc = d2d_device.CreateDeviceContext(Default::default())?;
            dc.SetUnitMode(D2D1_UNIT_MODE_DIPS);
            dc.SetDpi(dpi, dpi);

            let factory2: IDXGIFactory2 = factory6.cast()?;
            let w = width_px.max(64);
            let h = height_px.max(64);
            let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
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
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };
            let swapchain = factory2.CreateSwapChainForComposition(&d3d, &sc_desc, None)?;

            let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device)?;
            let target = dcomp.CreateTargetForHwnd(hwnd, true)?;
            let visual = dcomp.CreateVisual()?;
            visual.SetContent(&swapchain)?;
            target.SetRoot(&visual)?;
            dcomp.Commit()?;

            let brush = dc.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 1.0,
                },
                None,
            )?;

            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let tabular_typo = dwrite.CreateTypography().ok().inspect(|t| {
                let _ = t.AddFontFeature(DWRITE_FONT_FEATURE {
                    nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
                    parameter: 1,
                });
            });
            let ui_display_family = resolve_ui_font_family(&dwrite, lang, true);
            let ui_text_family = resolve_ui_font_family(&dwrite, lang, false);
            let font_display =
                make_font(&dwrite, ui_display_family, 26.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, false, lang)?;
            let font_title =
                make_font(&dwrite, ui_display_family, 15.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, false, lang)?;
            let font_heading =
                make_font(&dwrite, ui_text_family, 13.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, false, lang)?;
            let font_body =
                make_font(&dwrite, ui_text_family, 13.5, DWRITE_FONT_WEIGHT_NORMAL, false, lang)?;
            let font_body_semi =
                make_font(&dwrite, ui_text_family, 13.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, false, lang)?;
            let font_small =
                make_font(&dwrite, ui_text_family, 12.0, DWRITE_FONT_WEIGHT_NORMAL, false, lang)?;
            let font_tooltip =
                make_font(&dwrite, ui_text_family, 11.5, DWRITE_FONT_WEIGHT_NORMAL, true, lang)?;
            let font_caption =
                make_font(&dwrite, ui_text_family, 11.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, false, lang)?;
            let icon_family = resolve_icon_font_family(&dwrite);
            let font_icon = make_icon_font(&dwrite, icon_family, 16.0)?;
            let font_icon_sm = make_icon_font(&dwrite, icon_family, 14.0)?;
            let font_icon_caption = make_icon_font(&dwrite, icon_family, 10.0)?;

            let mut renderer = Self {
                _d3d: d3d,
                d2d_factory,
                _d2d_device: d2d_device,
                dc,
                dcomp,
                _target: target,
                visual,
                swapchain,
                target_bmp: None,
                brush,
                dwrite,
                tabular_typo,
                font_display,
                font_title,
                font_heading,
                font_body,
                font_body_semi,
                font_small,
                font_tooltip,
                font_caption,
                font_icon,
                font_icon_sm,
                font_icon_caption,
                bitmaps: HashMap::new(),
                width_px: w,
                height_px: h,
                dpi,
            };
            renderer.bind_backbuffer()?;
            Ok(renderer)
        }
    }

    /// Live-switches DirectWrite font family & locale when the user switches UI language.
    pub fn set_language(&mut self, lang: Lang) {
        unsafe {
            let ui_display_family = resolve_ui_font_family(&self.dwrite, lang, true);
            let ui_text_family = resolve_ui_font_family(&self.dwrite, lang, false);
            if let Ok(f) = make_font(&self.dwrite, ui_display_family, 26.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, false, lang) {
                self.font_display = f;
            }
            if let Ok(f) = make_font(&self.dwrite, ui_display_family, 15.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, false, lang) {
                self.font_title = f;
            }
            if let Ok(f) = make_font(&self.dwrite, ui_text_family, 13.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, false, lang) {
                self.font_heading = f;
            }
            if let Ok(f) = make_font(&self.dwrite, ui_text_family, 13.5, DWRITE_FONT_WEIGHT_NORMAL, false, lang) {
                self.font_body = f;
            }
            if let Ok(f) = make_font(&self.dwrite, ui_text_family, 13.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, false, lang) {
                self.font_body_semi = f;
            }
            if let Ok(f) = make_font(&self.dwrite, ui_text_family, 12.0, DWRITE_FONT_WEIGHT_NORMAL, false, lang) {
                self.font_small = f;
            }
            if let Ok(f) = make_font(&self.dwrite, ui_text_family, 11.5, DWRITE_FONT_WEIGHT_NORMAL, true, lang) {
                self.font_tooltip = f;
            }
            if let Ok(f) = make_font(&self.dwrite, ui_text_family, 11.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, false, lang) {
                self.font_caption = f;
            }
        }
    }

    pub fn resize(&mut self, width_px: u32, height_px: u32, dpi: f32) -> Result<()> {
        let w = width_px.max(64);
        let h = height_px.max(64);
        let dpi_changed = (dpi - self.dpi).abs() > 0.5;
        self.dpi = dpi;
        unsafe {
            self.dc.SetDpi(dpi, dpi);
            if w != self.width_px || h != self.height_px {
                self.dc.SetTarget(None);
                self.target_bmp = None;
                if let Err(e) = self.swapchain.ResizeBuffers(
                    2,
                    w,
                    h,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    Default::default(),
                ) {
                    // Try rebinding existing backbuffer so `dc` is not left targetless.
                    let _ = self.bind_backbuffer();
                    return Err(e);
                }
                self.width_px = w;
                self.height_px = h;
                self.bind_backbuffer()?;
                let _ = self.visual.SetContent(&self.swapchain);
                let _ = self.dcomp.Commit();
            } else if dpi_changed {
                self.dc.SetTarget(None);
                self.target_bmp = None;
                self.bind_backbuffer()?;
            }
        }
        Ok(())
    }

    fn bind_backbuffer(&mut self) -> Result<()> {
        unsafe {
            let surface: IDXGISurface = self.swapchain.GetBuffer(0)?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: self.dpi,
                dpiY: self.dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            };
            let bmp = self.dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))?;
            self.dc.SetTarget(&bmp);
            self.target_bmp = Some(bmp);
        }
        Ok(())
    }

    pub fn width_dip(&self) -> f32 {
        self.width_px as f32 * 96.0 / self.dpi
    }

    pub fn height_dip(&self) -> f32 {
        self.height_px as f32 * 96.0 / self.dpi
    }

    pub fn upload_thumbnail(&mut self, path: &str, width: u32, height: u32, bgra: &[u8]) -> bool {
        if width == 0 || height == 0 {
            return false;
        }
        let needed = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if bgra.len() < needed {
            return false;
        }
        unsafe {
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            if let Ok(bmp) = self.dc.CreateBitmap(
                D2D_SIZE_U { width, height },
                Some(bgra.as_ptr() as *const _),
                width * 4,
                &props,
            ) {
                self.bitmaps.insert(path.to_ascii_lowercase(), bmp);
                return true;
            }
        }
        false
    }

    pub fn evict_thumbnail(&mut self, key_lower: &str) {
        self.bitmaps.remove(key_lower);
    }

    /// Releases GPU `ID2D1Bitmap1` textures for library videos that were removed or evicted.
    pub fn prune_thumbnails(&mut self, keep_paths: &[String], preserve_key: &str) {
        let keep_lower: std::collections::HashSet<String> = keep_paths
            .iter()
            .map(|p| p.to_ascii_lowercase())
            .collect();
        let preserve_lower = preserve_key.to_ascii_lowercase();
        self.bitmaps
            .retain(|k, _| k == &preserve_lower || keep_lower.contains(k));
    }

    pub fn begin_frame(&self) {
        unsafe {
            self.dc.BeginDraw();
            // Clear to fully transparent so Win11 DWM Mica shows right through.
            self.dc.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));
        }
    }

    /// Ends the D2D frame and presents to DComp. Returns `true` if GPU device loss was detected
    /// (`D2DERR_RECREATE_TARGET` / `DXGI_ERROR_DEVICE_REMOVED` / `DXGI_ERROR_DEVICE_RESET`)
    /// so the caller can recreate the renderer cleanly.
    pub fn end_frame(&self) -> bool {
        const D2DERR_RECREATE_TARGET: i32 = 0x8899000Cu32 as i32;
        const DXGI_DEVICE_REMOVED: i32 = 0x887A0005u32 as i32;
        const DXGI_DEVICE_RESET: i32 = 0x887A0007u32 as i32;
        unsafe {
            let end_res = self.dc.EndDraw(None, None);
            // Present with sync_interval = 0 on DirectComposition swapchain: DWM itself VSync-composites
            // tear-free, while the UI thread NEVER stalls behind a busy GPU encoding 4K video!
            let pres_hr = self.swapchain.Present(0, DXGI_PRESENT(0));
            let _ = self.dcomp.Commit();

            let end_lost = matches!(
                end_res,
                Err(ref e) if e.code().0 == D2DERR_RECREATE_TARGET
                    || e.code().0 == DXGI_DEVICE_REMOVED
                    || e.code().0 == DXGI_DEVICE_RESET
            );
            let pres_lost = pres_hr.0 == DXGI_DEVICE_REMOVED || pres_hr.0 == DXGI_DEVICE_RESET;
            end_lost || pres_lost
        }
    }

    pub fn fill_round_rect(&self, rect: D2D_RECT_F, radius: f32, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            let rr = D2D1_ROUNDED_RECT {
                rect,
                radiusX: radius,
                radiusY: radius,
            };
            self.dc.FillRoundedRectangle(&rr, &self.brush);
        }
    }

    /// Frosted glass fill + top specular catchlight (border drawn separately by caller).
    pub fn fill_glass(&self, rect: D2D_RECT_F, radius: f32, bg: D2D1_COLOR_F, rim: D2D1_COLOR_F) {
        self.fill_round_rect(rect, radius, bg);
        let inset = radius.max(6.0);
        if rect.right - rect.left > inset * 2.0 + 4.0 {
            self.draw_line(
                rect.left + inset,
                rect.top + 0.75,
                rect.right - inset,
                rect.top + 0.75,
                rim,
                1.0,
            );
        }
    }

    fn make_linear_gradient(
        &self,
        start: D2D_POINT_2F,
        end: D2D_POINT_2F,
        stops: &[D2D1_GRADIENT_STOP],
    ) -> Option<ID2D1LinearGradientBrush> {
        unsafe {
            let col = ID2D1RenderTarget::CreateGradientStopCollection(
                &self.dc,
                stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            )
            .ok()?;
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: start,
                endPoint: end,
            };
            self.dc.CreateLinearGradientBrush(&props, None, &col).ok()
        }
    }

    /// Fills a rounded pill/button with a silky 3-stop chromatic gradient (e.g. Gemini Rose -> Peach -> Gold).
    pub fn fill_round_rect_gradient(
        &self,
        rect: D2D_RECT_F,
        radius: f32,
        c0: D2D1_COLOR_F,
        c1: D2D1_COLOR_F,
        c2: D2D1_COLOR_F,
    ) {
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: c0,
            },
            D2D1_GRADIENT_STOP {
                position: 0.52,
                color: c1,
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: c2,
            },
        ];
        if let Some(grad) = self.make_linear_gradient(
            D2D_POINT_2F {
                x: rect.left,
                y: rect.bottom,
            },
            D2D_POINT_2F {
                x: rect.right,
                y: rect.top,
            },
            &stops,
        ) {
            let rr = D2D1_ROUNDED_RECT {
                rect,
                radiusX: radius,
                radiusY: radius,
            };
            unsafe {
                self.dc.FillRoundedRectangle(&rr, &grad);
            }
        } else {
            self.fill_round_rect(rect, radius, c0);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_gradient_line(
        &self,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        c0: D2D1_COLOR_F,
        c1: D2D1_COLOR_F,
        width: f32,
    ) {
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: c0,
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: c1,
            },
        ];
        if let Some(grad) = self.make_linear_gradient(
            D2D_POINT_2F { x: x1, y: y1 },
            D2D_POINT_2F { x: x2, y: y2 },
            &stops,
        ) {
            unsafe {
                self.dc.DrawLine(
                    D2D_POINT_2F { x: x1, y: y1 },
                    D2D_POINT_2F { x: x2, y: y2 },
                    &grad,
                    width,
                    None,
                );
            }
        } else {
            self.draw_line(x1, y1, x2, y2, c0, width);
        }
    }

    /// Renders a subtle atmospheric backdrop cleanly over Windows 11 Mica and the left nav rail.
    /// For `Win11` native theme (`!p.ambient_waves`), draws pure stock Win11 frosted nav rail + neutral hairline.
    pub fn draw_ambient_flow_backdrop(
        &self,
        w: f32,
        h: f32,
        nav_w: f32,
        body_top: f32,
        rail_bottom: f32,
        p: &ThemePalette,
    ) {
        if p.ambient_waves {
            // 1. Ultra-soft top-to-bottom atmospheric wash (keeps Win11 Mica alive underneath)
            let wash_h = (h * 0.44).clamp(140.0, 240.0);
            let wash_stops = [
                D2D1_GRADIENT_STOP {
                    position: 0.0,
                    color: p.bg_wash_top,
                },
                D2D1_GRADIENT_STOP {
                    position: 0.55,
                    color: p.bg_wash_mid,
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: D2D1_COLOR_F {
                        r: p.bg_wash_mid.r,
                        g: p.bg_wash_mid.g,
                        b: p.bg_wash_mid.b,
                        a: 0.0,
                    },
                },
            ];
            if let Some(grad) = self.make_linear_gradient(
                D2D_POINT_2F { x: 0.0, y: 0.0 },
                D2D_POINT_2F { x: w * 0.35, y: wash_h },
                &wash_stops,
            ) {
                unsafe {
                    self.dc.FillRectangle(
                        &D2D_RECT_F {
                            left: 0.0,
                            top: 0.0,
                            right: w,
                            bottom: wash_h,
                        },
                        &grad,
                    );
                }
            }

            // 2. Two whisper-subtle sweeping 3-stop chromatic S-wave ribbons across top edge
            let wave_alpha_1 = if p.dark { 0.09 } else { 0.07 };
            let wave_alpha_2 = if p.dark { 0.06 } else { 0.045 };
            self.draw_ambient_wave_stroke(
                w,
                42.0,
                20.0,
                D2D1_COLOR_F {
                    a: wave_alpha_1,
                    ..p.accent_start
                },
                D2D1_COLOR_F {
                    a: wave_alpha_1 * 1.15,
                    ..p.accent_mid
                },
                D2D1_COLOR_F {
                    a: wave_alpha_1 * 1.10,
                    ..p.accent_end
                },
                18.0,
            );
            self.draw_ambient_wave_stroke(
                w,
                52.0,
                34.0,
                D2D1_COLOR_F {
                    a: wave_alpha_2,
                    ..p.mint_start
                },
                D2D1_COLOR_F {
                    a: wave_alpha_2 * 1.10,
                    ..p.mint_mid
                },
                D2D1_COLOR_F {
                    a: wave_alpha_2,
                    ..p.mint_end
                },
                10.0,
            );
        }

        if p.ambient_waves {
            // Left navigation rail frosted glass fill + vertical 1px divider (below seamless titlebar)
            unsafe {
                self.brush.SetColor(&p.header_bg);
                self.dc.FillRectangle(
                    &D2D_RECT_F {
                        left: 0.0,
                        top: body_top,
                        right: nav_w,
                        bottom: rail_bottom,
                    },
                    &self.brush,
                );
            }
            self.draw_line(nav_w, body_top, nav_w, rail_bottom, p.divider, 1.0);
        } else {
            // Stock Windows 11 Fluent 2 shell: top titlebar & left nav stay pure transparent Mica,
            // while the right content area gets a subtle rounded LayerFill surface.
            let clip_rc = D2D_RECT_F {
                left: nav_w,
                top: body_top,
                right: w,
                bottom: rail_bottom,
            };
            let layer_rc = D2D_RECT_F {
                left: nav_w + 0.5,
                top: body_top + 0.5,
                right: w + 12.0,
                bottom: rail_bottom + 12.0,
            };
            unsafe {
                self.dc
                    .PushAxisAlignedClip(&clip_rc, D2D1_ANTIALIAS_MODE_ALIASED);
                self.fill_round_rect(layer_rc, 8.0, p.layer_bg);
                self.stroke_round_rect(layer_rc, 8.0, p.layer_border, 1.0);
                self.dc.PopAxisAlignedClip();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_ambient_wave_stroke(
        &self,
        w: f32,
        y_left: f32,
        y_right: f32,
        c0: D2D1_COLOR_F,
        c1: D2D1_COLOR_F,
        c2: D2D1_COLOR_F,
        stroke_w: f32,
    ) {
        unsafe {
            let Ok(path) = self.d2d_factory.CreatePathGeometry() else {
                return;
            };
            let Ok(sink) = path.Open() else {
                return;
            };
            sink.BeginFigure(D2D_POINT_2F { x: -16.0, y: y_left }, D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: D2D_POINT_2F {
                    x: w * 0.28,
                    y: y_left - 24.0,
                },
                point2: D2D_POINT_2F {
                    x: w * 0.62,
                    y: y_right + 22.0,
                },
                point3: D2D_POINT_2F {
                    x: w + 16.0,
                    y: y_right,
                },
            });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            let _ = sink.Close();

            let stops = [
                D2D1_GRADIENT_STOP {
                    position: 0.0,
                    color: c0,
                },
                D2D1_GRADIENT_STOP {
                    position: 0.5,
                    color: c1,
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: c2,
                },
            ];
            if let Some(grad) = self.make_linear_gradient(
                D2D_POINT_2F { x: 0.0, y: y_left },
                D2D_POINT_2F { x: w, y: y_right },
                &stops,
            ) {
                self.dc.DrawGeometry(&path, &grad, stroke_w, None);
            }
        }
    }

    pub fn stroke_round_rect(
        &self,
        rect: D2D_RECT_F,
        radius: f32,
        color: D2D1_COLOR_F,
        width: f32,
    ) {
        unsafe {
            self.brush.SetColor(&color);
            let rr = D2D1_ROUNDED_RECT {
                rect,
                radiusX: radius,
                radiusY: radius,
            };
            self.dc.DrawRoundedRectangle(&rr, &self.brush, width, None);
        }
    }

    /// Fluent 2 `ControlElevationBorder`: asymmetric vertical linear gradient stroke
    /// (subtle highlight along the top edge -> darker grounding shadow along the bottom edge).
    pub fn stroke_elevation_round_rect(
        &self,
        rect: D2D_RECT_F,
        radius: f32,
        top_col: D2D1_COLOR_F,
        bottom_col: D2D1_COLOR_F,
        width: f32,
    ) {
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: top_col,
            },
            D2D1_GRADIENT_STOP {
                position: 0.85,
                color: bottom_col,
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: bottom_col,
            },
        ];
        if let Some(grad) = self.make_linear_gradient(
            D2D_POINT_2F {
                x: rect.left,
                y: rect.top,
            },
            D2D_POINT_2F {
                x: rect.left,
                y: rect.bottom,
            },
            &stops,
        ) {
            let rr = D2D1_ROUNDED_RECT {
                rect,
                radiusX: radius,
                radiusY: radius,
            };
            unsafe {
                self.dc.DrawRoundedRectangle(&rr, &grad, width, None);
            }
        } else {
            self.stroke_round_rect(rect, radius, bottom_col, width);
        }
    }

    pub fn fill_circle(&self, cx: f32, cy: f32, r: f32, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            let ell = windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: cy },
                radiusX: r,
                radiusY: r,
            };
            self.dc.FillEllipse(&ell, &self.brush);
        }
    }

    pub fn stroke_circle(&self, cx: f32, cy: f32, r: f32, color: D2D1_COLOR_F, width: f32) {
        unsafe {
            self.brush.SetColor(&color);
            let ell = windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: cy },
                radiusX: r,
                radiusY: r,
            };
            self.dc.DrawEllipse(&ell, &self.brush, width, None);
        }
    }

    pub fn draw_line(&self, x1: f32, y1: f32, x2: f32, y2: f32, color: D2D1_COLOR_F, width: f32) {
        unsafe {
            self.brush.SetColor(&color);
            self.dc.DrawLine(
                D2D_POINT_2F { x: x1, y: y1 },
                D2D_POINT_2F { x: x2, y: y2 },
                &self.brush,
                width,
                None,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &self,
        text: &str,
        rect: D2D_RECT_F,
        format: &IDWriteTextFormat,
        color: D2D1_COLOR_F,
        align_center: bool,
        align_right: bool,
        v_center: bool,
    ) {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let _ = format.SetTextAlignment(if align_center {
                DWRITE_TEXT_ALIGNMENT_CENTER
            } else if align_right {
                DWRITE_TEXT_ALIGNMENT_TRAILING
            } else {
                DWRITE_TEXT_ALIGNMENT_LEADING
            });
            let _ = format.SetParagraphAlignment(if v_center {
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER
            } else {
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR
            });
            self.brush.SetColor(&color);
            self.dc.DrawText(
                &wide,
                format,
                &rect,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    /// Draws text with OpenType tabular figures (`tnum`) so digits occupy identical horizontal
    /// advance widths and never jitter horizontally while scrubbing sliders or timers.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_tabular(
        &self,
        text: &str,
        rect: D2D_RECT_F,
        format: &IDWriteTextFormat,
        color: D2D1_COLOR_F,
        align_center: bool,
        align_right: bool,
        v_center: bool,
    ) {
        let wide: Vec<u16> = text.encode_utf16().collect();
        let max_w = (rect.right - rect.left).max(1.0);
        let max_h = (rect.bottom - rect.top).max(1.0);
        unsafe {
            let Ok(layout) = self
                .dwrite
                .CreateTextLayout(&wide, format, max_w, max_h)
            else {
                self.draw_text(text, rect, format, color, align_center, align_right, v_center);
                return;
            };
            let _ = layout.SetTextAlignment(if align_center {
                DWRITE_TEXT_ALIGNMENT_CENTER
            } else if align_right {
                DWRITE_TEXT_ALIGNMENT_TRAILING
            } else {
                DWRITE_TEXT_ALIGNMENT_LEADING
            });
            let _ = layout.SetParagraphAlignment(if v_center {
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER
            } else {
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR
            });
            if let Some(ref typo) = self.tabular_typo {
                let _ = layout.SetTypography(
                    typo,
                    DWRITE_TEXT_RANGE {
                        startPosition: 0,
                        length: wide.len() as u32,
                    },
                );
            }
            self.brush.SetColor(&color);
            self.dc.DrawTextLayout(
                D2D_POINT_2F {
                    x: rect.left,
                    y: rect.top,
                },
                &layout,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
    }

    /// Draws an uncropped square/logo bitmap with crisp high-quality cubic filtering.
    pub fn draw_bitmap_fit(&self, key: &str, dst: D2D_RECT_F) -> bool {
        let key_lower = key.to_ascii_lowercase();
        let Some(bmp) = self.bitmaps.get(&key_lower) else {
            return false;
        };
        unsafe {
            self.dc.DrawBitmap(
                bmp,
                Some(&dst),
                1.0,
                D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                None,
                None,
            );
        }
        true
    }

    /// Draws a cover-cropped video thumbnail clipped cleanly to a true rounded rectangle
    /// with crisp high-quality cubic filtering. Optionally overlays a smooth bottom gradient scrim
    /// in Grid mode so overlaid white filenames stay legible.
    pub fn draw_thumbnail_rounded(
        &self,
        path: &str,
        dst: D2D_RECT_F,
        radius: f32,
        draw_scrim: bool,
        hovered: bool,
    ) -> bool {
        let key_lower = path.to_ascii_lowercase();
        let Some(bmp) = self.bitmaps.get(&key_lower) else {
            return false;
        };
        unsafe {
            let rr = D2D1_ROUNDED_RECT {
                rect: dst,
                radiusX: radius,
                radiusY: radius,
            };
            let mask = self.d2d_factory.CreateRoundedRectangleGeometry(&rr).ok();
            let pushed = if let Some(ref geo) = mask {
                let params = D2D1_LAYER_PARAMETERS1 {
                    contentBounds: dst,
                    geometricMask: std::mem::ManuallyDrop::new(Some(geo.clone().into())),
                    maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                    maskTransform: Matrix3x2::identity(),
                    opacity: 1.0,
                    opacityBrush: std::mem::ManuallyDrop::new(None),
                    layerOptions: D2D1_LAYER_OPTIONS1_NONE,
                };
                self.dc.PushLayer(&params, None);
                let _ = std::mem::ManuallyDrop::into_inner(params.geometricMask);
                let _ = std::mem::ManuallyDrop::into_inner(params.opacityBrush);
                true
            } else {
                false
            };

            let size = bmp.GetSize();
            let sw = size.width.max(1.0);
            let sh = size.height.max(1.0);
            let dw = (dst.right - dst.left).max(1.0);
            let dh = (dst.bottom - dst.top).max(1.0);
            let sar = sw / sh;
            let dar = dw / dh;

            let src = if sar > dar {
                let cw = sh * dar;
                let x = (sw - cw) * 0.5;
                D2D_RECT_F {
                    left: x,
                    top: 0.0,
                    right: x + cw,
                    bottom: sh,
                }
            } else {
                let ch = sw / dar;
                let y = (sh - ch) * 0.5;
                D2D_RECT_F {
                    left: 0.0,
                    top: y,
                    right: sw,
                    bottom: y + ch,
                }
            };

            self.dc.DrawBitmap(
                bmp,
                Some(&dst),
                1.0,
                D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                Some(&src),
                None,
            );

            if draw_scrim {
                let scrim_top = (dst.bottom - 44.0).max(dst.top);
                let scrim_stops = [
                    D2D1_GRADIENT_STOP {
                        position: 0.0,
                        color: D2D1_COLOR_F {
                            r: 0.02,
                            g: 0.06,
                            b: 0.12,
                            a: 0.0,
                        },
                    },
                    D2D1_GRADIENT_STOP {
                        position: 0.52,
                        color: D2D1_COLOR_F {
                            r: 0.02,
                            g: 0.06,
                            b: 0.12,
                            a: if hovered { 0.62 } else { 0.48 },
                        },
                    },
                    D2D1_GRADIENT_STOP {
                        position: 1.0,
                        color: D2D1_COLOR_F {
                            r: 0.02,
                            g: 0.05,
                            b: 0.11,
                            a: if hovered { 0.88 } else { 0.78 },
                        },
                    },
                ];
                if let Some(grad) = self.make_linear_gradient(
                    D2D_POINT_2F {
                        x: dst.left,
                        y: scrim_top,
                    },
                    D2D_POINT_2F {
                        x: dst.left,
                        y: dst.bottom,
                    },
                    &scrim_stops,
                ) {
                    self.dc.FillRectangle(
                        &D2D_RECT_F {
                            left: dst.left,
                            top: scrim_top,
                            right: dst.right,
                            bottom: dst.bottom,
                        },
                        &grad,
                    );
                }
            }

            if pushed {
                self.dc.PopLayer();
            }
        }
        true
    }

    /// Renders a clean minimalist geometric flowing progress bar.
    pub fn draw_flow_progress(
        &self,
        track: D2D_RECT_F,
        progress: f32,
        phase: f32,
        p: &ThemePalette,
    ) {
        unsafe {
            super::flow_progress::draw_flow_progress(
                &self.d2d_factory,
                &self.dc,
                &self.brush,
                track,
                progress,
                phase,
                p,
            );
        }
    }
}

unsafe fn resolve_ui_font_family(
    dwrite: &IDWriteFactory,
    lang: Lang,
    display: bool,
) -> &'static str {
    if !matches!(lang, Lang::En | Lang::Es | Lang::Fr) {
        return lang.font_family();
    }
    let candidate = if display {
        "Segoe UI Variable Display"
    } else {
        "Segoe UI Variable Text"
    };
    let mut coll: Option<IDWriteFontCollection> = None;
    if dwrite.GetSystemFontCollection(&mut coll, false).is_ok() {
        if let Some(coll) = coll {
            let mut idx = 0u32;
            let mut exists = BOOL::default();
            if coll
                .FindFamilyName(&HSTRING::from(candidate), &mut idx, &mut exists)
                .is_ok()
                && exists.as_bool()
            {
                return candidate;
            }
        }
    }
    lang.font_family()
}

unsafe fn make_font(
    dwrite: &IDWriteFactory,
    family_name: &str,
    size: f32,
    weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
    wrap: bool,
    lang: Lang,
) -> Result<IDWriteTextFormat> {
    let family = HSTRING::from(family_name);
    let locale = HSTRING::from(lang.locale_tag());
    let fmt = dwrite.CreateTextFormat(
        &family,
        None,
        weight,
        DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_STRETCH_NORMAL,
        size,
        &locale,
    )?;
    let _ = fmt.SetWordWrapping(if wrap {
        DWRITE_WORD_WRAPPING_WRAP
    } else {
        DWRITE_WORD_WRAPPING_NO_WRAP
    });
    let trimming = DWRITE_TRIMMING {
        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
        delimiter: 0,
        delimiterCount: 0,
    };
    let ellipsis = dwrite.CreateEllipsisTrimmingSign(&fmt).ok();
    let _ = fmt.SetTrimming(&trimming, ellipsis.as_ref());
    Ok(fmt)
}

unsafe fn resolve_icon_font_family(dwrite: &IDWriteFactory) -> &'static str {
    let mut coll: Option<IDWriteFontCollection> = None;
    if dwrite.GetSystemFontCollection(&mut coll, false).is_ok() {
        if let Some(coll) = coll {
            let mut idx = 0u32;
            let mut exists = BOOL::default();
            if coll
                .FindFamilyName(&HSTRING::from("Segoe Fluent Icons"), &mut idx, &mut exists)
                .is_ok()
                && exists.as_bool()
            {
                return "Segoe Fluent Icons";
            }
        }
    }
    "Segoe MDL2 Assets"
}

unsafe fn make_icon_font(
    dwrite: &IDWriteFactory,
    family_name: &str,
    size: f32,
) -> Result<IDWriteTextFormat> {
    let family = HSTRING::from(family_name);
    let locale = HSTRING::from("en-US");
    let fmt = dwrite.CreateTextFormat(
        &family,
        None,
        DWRITE_FONT_WEIGHT_NORMAL,
        DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_STRETCH_NORMAL,
        size,
        &locale,
    )?;
    let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
    Ok(fmt)
}
