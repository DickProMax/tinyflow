use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D1_GRADIENT_STOP,
    D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext, ID2D1Factory1, ID2D1RenderTarget, ID2D1SolidColorBrush,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2,
    D2D1_LAYER_OPTIONS1_NONE, D2D1_LAYER_PARAMETERS1, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_ROUNDED_RECT,
};

use super::theme::{rgba, ThemePalette};

/// Computes the horizontal fill width and normalized stripe scroll offset for the geometric
/// flowing progress bar.
pub fn compute_flow_metrics(track_w: f32, progress: f32, phase: f32, period: f32) -> (f32, f32) {
    let w = track_w.max(8.0);
    let frac = progress.clamp(0.0, 1.0);
    let fill_w = (w * frac.max(0.025)).min(w);
    let p = period.max(8.0);
    let offset = (phase * 14.0).rem_euclid(p);
    (fill_w, offset)
}

/// Renders a clean, minimalist geometric flowing progress bar:
/// - Rounded glass trough
/// - Smooth 3-stop theme-accent linear gradient fill
/// - Gently gliding parallel angled geometric light ribbons (single batched `ID2D1PathGeometry`)
/// - Subtle specular glow at the advancing edge
pub unsafe fn draw_flow_progress(
    factory: &ID2D1Factory1,
    dc: &ID2D1DeviceContext,
    brush: &ID2D1SolidColorBrush,
    track: D2D_RECT_F,
    progress: f32,
    phase: f32,
    p: &ThemePalette,
) {
    let w = (track.right - track.left).max(8.0);
    let h = (track.bottom - track.top).max(6.0);
    let r = (h * 0.5).min(8.0);
    let period = (h * 2.2).clamp(18.0, 32.0);
    let (fill_w, offset) = compute_flow_metrics(w, progress, phase, period);

    let rr = D2D1_ROUNDED_RECT {
        rect: track,
        radiusX: r,
        radiusY: r,
    };

    // 1. Calm trough bed
    let trough_bg = if p.dark {
        rgba(255, 255, 255, 0.08)
    } else {
        rgba(15, 23, 42, 0.08)
    };
    brush.SetColor(&trough_bg);
    dc.FillRoundedRectangle(&rr, brush);

    // 2. Clip active progress fill + geometric flow bands cleanly to the filled rounded capsule
    let fill_rect = D2D_RECT_F {
        left: track.left,
        top: track.top,
        right: (track.left + fill_w).min(track.right),
        bottom: track.bottom,
    };
    let fill_rr = D2D1_ROUNDED_RECT {
        rect: fill_rect,
        radiusX: r,
        radiusY: r,
    };

    let mask = factory.CreateRoundedRectangleGeometry(&fill_rr).ok();
    let pushed = if let Some(ref geo) = mask {
        let params = D2D1_LAYER_PARAMETERS1 {
            contentBounds: fill_rect,
            geometricMask: std::mem::ManuallyDrop::new(Some(geo.clone().into())),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Matrix3x2::identity(),
            opacity: 1.0,
            opacityBrush: std::mem::ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS1_NONE,
        };
        dc.PushLayer(&params, None);
        let _ = std::mem::ManuallyDrop::into_inner(params.geometricMask);
        let _ = std::mem::ManuallyDrop::into_inner(params.opacityBrush);
        true
    } else {
        false
    };

    // Smooth 3-stop theme-harmonized gradient body
    let stops = [
        D2D1_GRADIENT_STOP {
            position: 0.0,
            color: p.accent_start,
        },
        D2D1_GRADIENT_STOP {
            position: 0.55,
            color: p.accent_mid,
        },
        D2D1_GRADIENT_STOP {
            position: 1.0,
            color: p.accent_end,
        },
    ];
    if let Ok(coll) = ID2D1RenderTarget::CreateGradientStopCollection(
        dc,
        &stops,
        D2D1_GAMMA_2_2,
        D2D1_EXTEND_MODE_CLAMP,
    ) {
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: D2D_POINT_2F {
                x: track.left,
                y: track.top,
            },
            endPoint: D2D_POINT_2F {
                x: fill_rect.right.max(track.left + 1.0),
                y: track.bottom,
            },
        };
        if let Ok(gbrush) = dc.CreateLinearGradientBrush(&props, None, &coll) {
            dc.FillRectangle(&fill_rect, &gbrush);
        }
    }

    // 3. Minimalist parallel geometric flow bands batched into ONE ID2D1PathGeometry
    if let Ok(stripes_geo) = factory.CreatePathGeometry() {
        if let Ok(sink) = stripes_geo.Open() {
            let band_w = period * 0.36;
            let slant = h * 0.65;
            let mut sx = track.left - period - slant + offset;
            let limit = fill_rect.right + period;
            while sx < limit {
                sink.BeginFigure(
                    D2D_POINT_2F {
                        x: sx + slant,
                        y: track.top - 1.0,
                    },
                    D2D1_FIGURE_BEGIN_FILLED,
                );
                sink.AddLine(D2D_POINT_2F {
                    x: sx + slant + band_w,
                    y: track.top - 1.0,
                });
                sink.AddLine(D2D_POINT_2F {
                    x: sx + band_w,
                    y: track.bottom + 1.0,
                });
                sink.AddLine(D2D_POINT_2F {
                    x: sx,
                    y: track.bottom + 1.0,
                });
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                sx += period;
            }
            let _ = sink.Close();
            let ribbon_col = D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: if p.dark { 0.16 } else { 0.22 },
            };
            brush.SetColor(&ribbon_col);
            dc.FillGeometry(&stripes_geo, brush, None);
        }
    }

    // 4. Subtle luminous specular highlight right at the advancing progress edge
    if fill_w > 12.0 {
        let glow_w = (h * 1.4).min(fill_w * 0.35);
        let glow_rect = D2D_RECT_F {
            left: fill_rect.right - glow_w,
            top: track.top,
            right: fill_rect.right,
            bottom: track.bottom,
        };
        let glow_stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: rgba(255, 255, 255, 0.0),
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: rgba(255, 255, 255, 0.32),
            },
        ];
        if let Ok(coll) = ID2D1RenderTarget::CreateGradientStopCollection(
            dc,
            &glow_stops,
            D2D1_GAMMA_2_2,
            D2D1_EXTEND_MODE_CLAMP,
        ) {
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: D2D_POINT_2F {
                    x: glow_rect.left,
                    y: track.top,
                },
                endPoint: D2D_POINT_2F {
                    x: glow_rect.right,
                    y: track.top,
                },
            };
            if let Ok(gbrush) = dc.CreateLinearGradientBrush(&props, None, &coll) {
                dc.FillRectangle(&glow_rect, &gbrush);
            }
        }
    }

    if pushed {
        dc.PopLayer();
    }

    // 5. Crisp hairline outer capsule border
    brush.SetColor(&p.control_border);
    dc.DrawRoundedRectangle(&rr, brush, 0.9, None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flow_metrics_clamp_progress_and_wrap_phase_smoothly() {
        let (w0, o0) = compute_flow_metrics(400.0, 0.0, 0.0, 24.0);
        assert!((w0 - 10.0).abs() < 0.01);
        assert_eq!(o0, 0.0);

        let (w50, o1) = compute_flow_metrics(400.0, 0.5, 1.0, 24.0);
        assert!((w50 - 200.0).abs() < 0.01);
        assert!((o1 - 14.0).abs() < 0.01);

        let (w100, o2) = compute_flow_metrics(400.0, 1.5, 2.0, 24.0);
        assert!((w100 - 400.0).abs() < 0.01);
        assert!((o2 - 4.0).abs() < 0.01); // 28 % 24 = 4
    }
}
