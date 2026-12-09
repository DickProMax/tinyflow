use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_BEZIER_SEGMENT, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW,
    D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP, D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext, ID2D1Factory1, ID2D1PathGeometry, ID2D1RenderTarget, ID2D1SolidColorBrush,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2,
    D2D1_LAYER_OPTIONS1_NONE, D2D1_LAYER_PARAMETERS1, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_ROUNDED_RECT,
};

use super::theme::{rgba, ThemePalette};

/// Evaluates the vertical offset of a simplified smooth flowing water wave at `x`.
pub fn eval_water_wave_y(
    x: f32,
    x0: f32,
    base_y: f32,
    amp: f32,
    wavelength: f32,
    phase: f32,
) -> f32 {
    let k = std::f32::consts::TAU / wavelength.max(16.0);
    let t = (x - x0) * k - phase;
    base_y - amp * t.sin()
}

/// Computes the filled progress width (with a tiny active minimum so waves remain visible at 0%).
pub fn compute_fill_width(track_w: f32, progress: f32) -> f32 {
    let w = track_w.max(8.0);
    let frac = progress.clamp(0.0, 1.0);
    (w * frac.max(0.03)).min(w)
}

unsafe fn build_smooth_wave_path(
    factory: &ID2D1Factory1,
    x0: f32,
    x1: f32,
    base_y: f32,
    bottom_y: f32,
    amp: f32,
    wavelength: f32,
    phase: f32,
    filled: bool,
) -> Option<ID2D1PathGeometry> {
    if x1 <= x0 + 1.0 {
        return None;
    }
    let geo = factory.CreatePathGeometry().ok()?;
    let sink = geo.Open().ok()?;

    let wl = wavelength.max(16.0);
    let k = std::f32::consts::TAU / wl;
    let steps = (((x1 - x0) / 14.0).ceil() as usize).clamp(4, 48);
    let dx = (x1 - x0) / steps as f32;
    let third = dx / 3.0;

    let sample_y = |x: f32| eval_water_wave_y(x, x0, base_y, amp, wl, phase);
    let sample_dy = |x: f32| -amp * k * ((x - x0) * k - phase).cos();

    let y0 = sample_y(x0);
    if filled {
        sink.BeginFigure(D2D_POINT_2F { x: x0, y: bottom_y }, D2D1_FIGURE_BEGIN_FILLED);
        sink.AddLine(D2D_POINT_2F { x: x0, y: y0 });
    } else {
        sink.BeginFigure(D2D_POINT_2F { x: x0, y: y0 }, D2D1_FIGURE_BEGIN_HOLLOW);
    }

    for s in 0..steps {
        let xa = x0 + s as f32 * dx;
        let xb = x0 + (s + 1) as f32 * dx;
        let ya = sample_y(xa);
        let yb = sample_y(xb);
        let dya = sample_dy(xa);
        let dyb = sample_dy(xb);
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1: D2D_POINT_2F {
                x: xa + third,
                y: ya + dya * third,
            },
            point2: D2D_POINT_2F {
                x: xb - third,
                y: yb - dyb * third,
            },
            point3: D2D_POINT_2F { x: xb, y: yb },
        });
    }

    if filled {
        sink.AddLine(D2D_POINT_2F { x: x1, y: bottom_y });
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
    } else {
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
    }
    let _ = sink.Close();
    Some(geo.into())
}

/// Renders a clean, simplified multi-wave flowing water progress bar:
/// - Translucent rounded water channel
/// - 3 parallax-layered smooth cubic-Bézier water waves gliding forward at distinct speeds
/// - Crisp translucent surface-crest highlight + 2 minimal drifting water-stream shimmer curves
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
    let h = (track.bottom - track.top).max(8.0);
    let r = (h * 0.5).min(9.0);
    let fill_w = compute_fill_width(w, progress);

    let rr = D2D1_ROUNDED_RECT {
        rect: track,
        radiusX: r,
        radiusY: r,
    };

    // 1. Calm water channel trough
    let trough_bg = if p.dark {
        rgba(255, 255, 255, 0.08)
    } else {
        rgba(15, 23, 42, 0.07)
    };
    brush.SetColor(&trough_bg);
    dc.FillRoundedRectangle(&rr, brush);

    // 2. Clip the multi-wave water body cleanly to the filled progress pill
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

    let x0 = track.left - 2.0;
    let x1 = fill_rect.right + 2.0;
    let bot = track.bottom + 2.0;

    // Soft ambient base fill inside the active progress zone so wave troughs stay luminous
    let base_tint = D2D1_COLOR_F {
        a: if p.dark { 0.24 } else { 0.18 },
        ..p.accent_start
    };
    brush.SetColor(&base_tint);
    dc.FillRectangle(&fill_rect, brush);

    // Layer A: Back swell (broad, gentle, slow parallax 0.65x)
    if let Some(geo) = build_smooth_wave_path(
        factory,
        x0,
        x1,
        track.top + h * 0.28,
        bot,
        h * 0.16,
        74.0,
        phase * 0.65 + 0.4,
        true,
    ) {
        let col = D2D1_COLOR_F {
            a: if p.dark { 0.45 } else { 0.36 },
            ..p.accent_start
        };
        brush.SetColor(&col);
        dc.FillGeometry(&geo, brush, None);
    }

    // Layer B: Mid water wave (medium wavelength, 1.0x speed, gradient fill)
    if let Some(geo) = build_smooth_wave_path(
        factory,
        x0,
        x1,
        track.top + h * 0.40,
        bot,
        h * 0.17,
        50.0,
        phase + 2.1,
        true,
    ) {
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: D2D1_COLOR_F { a: 0.78, ..p.accent_start },
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: D2D1_COLOR_F { a: 0.82, ..p.accent_mid },
            },
        ];
        if let Ok(coll) = ID2D1RenderTarget::CreateGradientStopCollection(
            dc,
            &stops,
            D2D1_GAMMA_2_2,
            D2D1_EXTEND_MODE_CLAMP,
        ) {
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: D2D_POINT_2F { x: track.left, y: track.top },
                endPoint: D2D_POINT_2F { x: fill_rect.right.max(track.left + 1.0), y: track.bottom },
            };
            if let Ok(gbrush) = dc.CreateLinearGradientBrush(&props, None, &coll) {
                dc.FillGeometry(&geo, &gbrush, None);
            }
        }
    }

    // Layer C: Front main water wave (crisp rhythm, 1.38x speed, vivid theme gradient)
    if let Some(geo) = build_smooth_wave_path(
        factory,
        x0,
        x1,
        track.top + h * 0.54,
        bot,
        h * 0.16,
        34.0,
        phase * 1.38 + 3.9,
        true,
    ) {
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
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
                startPoint: D2D_POINT_2F { x: track.left, y: track.top },
                endPoint: D2D_POINT_2F { x: fill_rect.right.max(track.left + 1.0), y: track.bottom },
            };
            if let Ok(gbrush) = dc.CreateLinearGradientBrush(&props, None, &coll) {
                dc.FillGeometry(&geo, &gbrush, None);
            }
        }
    }

    // Silky surface-crest specular line tracing the front water wave
    if let Some(crest) = build_smooth_wave_path(
        factory,
        x0,
        x1,
        track.top + h * 0.53,
        bot,
        h * 0.16,
        34.0,
        phase * 1.38 + 3.9,
        false,
    ) {
        brush.SetColor(&rgba(255, 255, 255, if p.dark { 0.44 } else { 0.58 }));
        dc.DrawGeometry(&crest, brush, 1.05, None);
    }

    // Subtle secondary flowing stream shimmer line inside the lower current
    if let Some(shimmer) = build_smooth_wave_path(
        factory,
        x0,
        x1,
        track.top + h * 0.78,
        bot,
        h * 0.09,
        46.0,
        phase * 1.12 + 1.1,
        false,
    ) {
        brush.SetColor(&rgba(255, 255, 255, if p.dark { 0.24 } else { 0.34 }));
        dc.DrawGeometry(&shimmer, brush, 0.9, None);
    }

    if pushed {
        dc.PopLayer();
    }

    // 3. Clean hairline outer capsule border
    brush.SetColor(&p.control_border);
    dc.DrawRoundedRectangle(&rr, brush, 0.9, None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_wave_fill_and_sine_height_stay_smooth_and_bounded() {
        assert!((compute_fill_width(400.0, 0.0) - 12.0).abs() < 0.01);
        assert!((compute_fill_width(400.0, 0.5) - 200.0).abs() < 0.01);
        assert!((compute_fill_width(400.0, 1.4) - 400.0).abs() < 0.01);

        let y0 = eval_water_wave_y(0.0, 0.0, 10.0, 2.5, 40.0, 0.0);
        let y_q = eval_water_wave_y(10.0, 0.0, 10.0, 2.5, 40.0, 0.0);
        assert!((y0 - 10.0).abs() < 0.001);
        assert!((y_q - 7.5).abs() < 0.001);
    }
}
