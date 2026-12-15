use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_BEZIER_SEGMENT, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW,
    D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP, D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext, ID2D1Factory1, ID2D1LinearGradientBrush, ID2D1PathGeometry,
    ID2D1RenderTarget, ID2D1SolidColorBrush, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2, D2D1_LAYER_OPTIONS1_NONE, D2D1_LAYER_PARAMETERS1,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_ROUNDED_RECT,
};

use super::theme::{rgba, ThemePalette};

/// Derives a rich 3-stop gradient `(start, mid, end)` from the active `ThemePalette`:
/// - For Warm / Ocean themes, uses their native 3-stop prism (`accent_start → accent_mid → accent_end`).
/// - For Win11 Default theme (whose accent stops are flat), automatically synthesizes a smooth
///   tonal gradient (deep shade → system accent → luminous tint) from the live Windows accent color.
pub fn theme_wave_gradient(p: &ThemePalette) -> (D2D1_COLOR_F, D2D1_COLOR_F, D2D1_COLOR_F) {
    let diff = (p.accent_start.r - p.accent_end.r).abs()
        + (p.accent_start.g - p.accent_end.g).abs()
        + (p.accent_start.b - p.accent_end.b).abs();
    if diff > 0.04 {
        return (p.accent_start, p.accent_mid, p.accent_end);
    }
    let a = p.accent;
    let deep = D2D1_COLOR_F {
        r: (a.r * 0.62).clamp(0.0, 1.0),
        g: (a.g * 0.68).clamp(0.0, 1.0),
        b: (a.b * 0.88).clamp(0.0, 1.0),
        a: 1.0,
    };
    let bright = D2D1_COLOR_F {
        r: (a.r + (1.0 - a.r) * 0.34).clamp(0.0, 1.0),
        g: (a.g + (1.0 - a.g) * 0.44).clamp(0.0, 1.0),
        b: (a.b + (1.0 - a.b) * 0.38).clamp(0.0, 1.0),
        a: 1.0,
    };
    (deep, a, bright)
}

fn with_alpha(c: D2D1_COLOR_F, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { a, ..c }
}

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

#[allow(clippy::too_many_arguments)]
unsafe fn make_three_stop_brush(
    dc: &ID2D1DeviceContext,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    c0: D2D1_COLOR_F,
    c1: D2D1_COLOR_F,
    c2: D2D1_COLOR_F,
) -> Option<ID2D1LinearGradientBrush> {
    let stops = [
        D2D1_GRADIENT_STOP { position: 0.0, color: c0 },
        D2D1_GRADIENT_STOP { position: 0.5, color: c1 },
        D2D1_GRADIENT_STOP { position: 1.0, color: c2 },
    ];
    let coll = ID2D1RenderTarget::CreateGradientStopCollection(
        dc,
        &stops,
        D2D1_GAMMA_2_2,
        D2D1_EXTEND_MODE_CLAMP,
    )
    .ok()?;
    let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
        startPoint: D2D_POINT_2F { x: x0, y: y0 },
        endPoint: D2D_POINT_2F { x: x1.max(x0 + 1.0), y: y1 },
    };
    dc.CreateLinearGradientBrush(&props, None, &coll).ok()
}

#[allow(clippy::too_many_arguments)]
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

/// Renders a simplified multi-wave flowing water progress bar whose full 3-stop gradient
/// automatically adapts to the active theme (Default / Warm / Cool, Light & Dark).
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
    let (g0, g1, g2) = theme_wave_gradient(p);

    let rr = D2D1_ROUNDED_RECT {
        rect: track,
        radiusX: r,
        radiusY: r,
    };

    // 1. Soft theme-tinted water channel trough
    if let Some(trough_brush) = make_three_stop_brush(
        dc,
        track.left,
        track.top,
        track.right,
        track.bottom,
        with_alpha(g0, if p.dark { 0.14 } else { 0.10 }),
        with_alpha(g1, if p.dark { 0.10 } else { 0.08 }),
        with_alpha(g2, if p.dark { 0.14 } else { 0.10 }),
    ) {
        dc.FillRoundedRectangle(&rr, &trough_brush);
    } else {
        brush.SetColor(&if p.dark {
            rgba(255, 255, 255, 0.08)
        } else {
            rgba(15, 23, 42, 0.07)
        });
        dc.FillRoundedRectangle(&rr, brush);
    }

    // 2. Clip the multi-wave gradient body cleanly to the filled progress capsule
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
    // Anchor gradient along the active fill span (with a gentle minimum width) so the full
    // 3-stop theme gradient stays vibrant at every percentage from 5% to 100%!
    let grad_end_x = fill_rect.right.max(track.left + w * 0.35);

    // Luminous soft gradient base inside the filled zone
    if let Some(base_brush) = make_three_stop_brush(
        dc,
        track.left,
        track.top,
        grad_end_x,
        track.bottom,
        with_alpha(g0, if p.dark { 0.28 } else { 0.22 }),
        with_alpha(g1, if p.dark { 0.24 } else { 0.20 }),
        with_alpha(g2, if p.dark { 0.28 } else { 0.22 }),
    ) {
        dc.FillRectangle(&fill_rect, &base_brush);
    }

    // Layer A: Back water wave (broad, slow 0.65x parallax, translucent 3-stop theme gradient)
    if let Some(geo) = build_smooth_wave_path(
        factory,
        x0,
        x1,
        track.top + h * 0.26,
        bot,
        h * 0.16,
        74.0,
        phase * 0.65 + 0.4,
        true,
    ) {
        if let Some(gbrush) = make_three_stop_brush(
            dc,
            track.left,
            track.top,
            grad_end_x,
            track.bottom,
            with_alpha(g0, if p.dark { 0.50 } else { 0.42 }),
            with_alpha(g1, if p.dark { 0.48 } else { 0.40 }),
            with_alpha(g2, if p.dark { 0.52 } else { 0.44 }),
        ) {
            dc.FillGeometry(&geo, &gbrush, None);
        }
    }

    // Layer B: Mid water wave (medium wavelength, 1.0x speed, rich 3-stop theme gradient)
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
        if let Some(gbrush) = make_three_stop_brush(
            dc,
            track.left,
            track.top,
            grad_end_x,
            track.bottom,
            with_alpha(g0, 0.78),
            with_alpha(g1, 0.82),
            with_alpha(g2, 0.80),
        ) {
            dc.FillGeometry(&geo, &gbrush, None);
        }
    }

    // Layer C: Front main water wave (crisp rhythm, 1.38x speed, full vivid 3-stop theme gradient)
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
        if let Some(gbrush) = make_three_stop_brush(
            dc,
            track.left,
            track.top,
            grad_end_x,
            track.bottom,
            g0,
            g1,
            g2,
        ) {
            dc.FillGeometry(&geo, &gbrush, None);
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
        brush.SetColor(&rgba(255, 255, 255, if p.dark { 0.48 } else { 0.62 }));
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

    // 3. Subtle theme-gradient outer capsule border
    if let Some(border_brush) = make_three_stop_brush(
        dc,
        track.left,
        track.top,
        track.right,
        track.bottom,
        with_alpha(g0, if p.dark { 0.45 } else { 0.38 }),
        with_alpha(g1, if p.dark { 0.42 } else { 0.36 }),
        with_alpha(g2, if p.dark { 0.45 } else { 0.38 }),
    ) {
        dc.DrawRoundedRectangle(&rr, &border_brush, 0.95, None);
    } else {
        brush.SetColor(&p.control_border);
        dc.DrawRoundedRectangle(&rr, brush, 0.9, None);
    }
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

    #[test]
    fn derives_distinct_three_stop_gradient_for_all_themes_including_flat_win11_accent() {
        for pal in [
            ThemePalette::warm_dark_palette(),
            ThemePalette::warm_light_palette(),
            ThemePalette::ocean_dark_palette(),
            ThemePalette::ocean_light_palette(),
            ThemePalette::win11_dark_palette(),
            ThemePalette::win11_light_palette(),
        ] {
            let (c0, c1, c2) = theme_wave_gradient(&pal);
            let span = (c0.r - c2.r).abs() + (c0.g - c2.g).abs() + (c0.b - c2.b).abs();
            assert!(
                span > 0.08,
                "expected visible gradient span across theme stops, got {span:.3}"
            );
            assert!(c1.a > 0.9);
        }
    }
}
