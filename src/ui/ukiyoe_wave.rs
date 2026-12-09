use std::sync::OnceLock;

use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_BEZIER_SEGMENT, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW,
    D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP, D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext, ID2D1Factory1, ID2D1PathGeometry, ID2D1RenderTarget, ID2D1SolidColorBrush,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2,
    D2D1_LAYER_OPTIONS1_NONE, D2D1_LAYER_PARAMETERS1, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_QUADRATIC_BEZIER_SEGMENT, D2D1_ROUNDED_RECT,
};

use super::theme::{rgba, ThemePalette};

/// Authentic Ukiyo-e (Hokusai Great Wave) curling crest body in SVG path coordinates (`0..44 × 0..24`).
pub const SVG_GREAT_WAVE_CREST: &str =
    "M 0 24 L 0 9 C 6 8.5 11 5.5 16 3 C 22 0.2 30 0.2 35 4.2 C 39 7.2 40.5 11.5 37.2 14.5 C 34.5 17 30.2 16.5 28.8 14.2 C 27.6 12.2 29.2 9.8 31.4 10.4 C 29.8 7.4 25.4 6.6 21.8 8.6 C 17.8 10.8 16.8 15.8 19.6 19.4 C 21.4 21.8 25 23.2 29 24 Z";

/// Iconic Hokusai finger-like ivory claw-foam cresting the wave tip (`0..44 × 0..24`).
pub const SVG_WAVE_CLAW_FOAM: &str =
    "M 14.5 4.4 C 19.8 0.8 28.6 0.4 34.8 4.1 C 38.6 6.4 40.8 9.8 39.2 13.0 C 37.8 11.4 36.2 10.4 34.4 11.2 C 36.0 9.0 34.6 6.6 32.0 6.8 C 33.4 4.8 30.8 3.2 27.8 4.4 C 25.0 5.5 23.2 3.8 20.6 5.2 C 18.4 6.4 16.4 6.6 14.5 4.4 Z";

/// Inner woodblock contour highlight curling inside the Great Wave hook (`0..44 × 0..24`).
pub const SVG_WAVE_INNER_INK: &str =
    "M 4 15.5 C 9 13.5 13.5 10.5 18.5 7.8 C 23.5 5.2 29.5 5.4 33.2 8.6";

/// Secondary lower eddy line (`0..44 × 0..24`).
pub const SVG_WAVE_EDDY_INK: &str =
    "M 2 20.2 C 7.5 18.8 12 16.2 16.2 13.8 C 19.5 12.0 23.2 11.8 25.8 13.6";

/// Traditional Edo Seigaiha (青海波) concentric fan arc (`0..24 × 0..12`).
pub const SVG_SEIGAIHA_OUTER: &str = "M 0 12 C 2 4.5 7.2 1 12 1 C 16.8 1 22 4.5 24 12";
pub const SVG_SEIGAIHA_MID: &str = "M 4 12 C 5.5 7 8.5 4.5 12 4.5 C 15.5 4.5 18.5 7 20 12";
pub const SVG_SEIGAIHA_INNER: &str = "M 8 12 C 9 9.5 10.4 8 12 8 C 13.6 8 15 9.5 16 12";

#[derive(Debug, Clone, PartialEq)]
pub enum SvgCmd {
    MoveTo(f32, f32),
    LineTo(f32, f32),
    CubicTo(f32, f32, f32, f32, f32, f32),
    QuadTo(f32, f32, f32, f32),
    Close,
}

/// Zero-dependency SVG path `d="..."` parser supporting `M/m, L/l, H/h, V/v, C/c, Q/q, Z/z`.
pub fn parse_svg_path(d: &str) -> Vec<SvgCmd> {
    let bytes = d.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut cmds = Vec::new();
    let mut cur_x = 0.0f32;
    let mut cur_y = 0.0f32;
    let mut start_x = 0.0f32;
    let mut start_y = 0.0f32;
    let mut last_cmd: u8 = 0;

    let skip_sep = |idx: &mut usize| {
        while *idx < len
            && matches!(bytes[*idx], b' ' | b'\t' | b'\r' | b'\n' | b',')
        {
            *idx += 1;
        }
    };

    let read_num = |idx: &mut usize| -> Option<f32> {
        skip_sep(idx);
        if *idx >= len {
            return None;
        }
        let start = *idx;
        if matches!(bytes[*idx], b'+' | b'-') {
            *idx += 1;
        }
        let mut seen_digit = false;
        let mut seen_dot = false;
        while *idx < len {
            let b = bytes[*idx];
            if b.is_ascii_digit() {
                seen_digit = true;
                *idx += 1;
            } else if b == b'.' && !seen_dot {
                seen_dot = true;
                *idx += 1;
            } else {
                break;
            }
        }
        if !seen_digit {
            *idx = start;
            return None;
        }
        std::str::from_utf8(&bytes[start..*idx]).ok()?.parse().ok()
    };

    loop {
        skip_sep(&mut i);
        if i >= len {
            break;
        }
        let cmd = if bytes[i].is_ascii_alphabetic() {
            let c = bytes[i];
            i += 1;
            last_cmd = c;
            c
        } else if last_cmd != 0 {
            match last_cmd {
                b'M' => b'L',
                b'm' => b'l',
                other => other,
            }
        } else {
            break;
        };

        match cmd {
            b'M' | b'm' => {
                let Some(x) = read_num(&mut i) else { break };
                let Some(y) = read_num(&mut i) else { break };
                if cmd == b'm' {
                    cur_x += x;
                    cur_y += y;
                } else {
                    cur_x = x;
                    cur_y = y;
                }
                start_x = cur_x;
                start_y = cur_y;
                cmds.push(SvgCmd::MoveTo(cur_x, cur_y));
            }
            b'L' | b'l' => {
                let Some(x) = read_num(&mut i) else { break };
                let Some(y) = read_num(&mut i) else { break };
                if cmd == b'l' {
                    cur_x += x;
                    cur_y += y;
                } else {
                    cur_x = x;
                    cur_y = y;
                }
                cmds.push(SvgCmd::LineTo(cur_x, cur_y));
            }
            b'H' | b'h' => {
                let Some(x) = read_num(&mut i) else { break };
                cur_x = if cmd == b'h' { cur_x + x } else { x };
                cmds.push(SvgCmd::LineTo(cur_x, cur_y));
            }
            b'V' | b'v' => {
                let Some(y) = read_num(&mut i) else { break };
                cur_y = if cmd == b'v' { cur_y + y } else { y };
                cmds.push(SvgCmd::LineTo(cur_x, cur_y));
            }
            b'C' | b'c' => {
                let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x3), Some(y3)) = (
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                ) else {
                    break;
                };
                if cmd == b'c' {
                    cmds.push(SvgCmd::CubicTo(
                        cur_x + x1,
                        cur_y + y1,
                        cur_x + x2,
                        cur_y + y2,
                        cur_x + x3,
                        cur_y + y3,
                    ));
                    cur_x += x3;
                    cur_y += y3;
                } else {
                    cmds.push(SvgCmd::CubicTo(x1, y1, x2, y2, x3, y3));
                    cur_x = x3;
                    cur_y = y3;
                }
            }
            b'Q' | b'q' => {
                let (Some(x1), Some(y1), Some(x2), Some(y2)) = (
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                ) else {
                    break;
                };
                if cmd == b'q' {
                    cmds.push(SvgCmd::QuadTo(cur_x + x1, cur_y + y1, cur_x + x2, cur_y + y2));
                    cur_x += x2;
                    cur_y += y2;
                } else {
                    cmds.push(SvgCmd::QuadTo(x1, y1, x2, y2));
                    cur_x = x2;
                    cur_y = y2;
                }
            }
            b'Z' | b'z' => {
                cur_x = start_x;
                cur_y = start_y;
                cmds.push(SvgCmd::Close);
            }
            _ => break,
        }
    }
    cmds
}

fn cached_svg(cell: &'static OnceLock<Vec<SvgCmd>>, d: &'static str) -> &'static [SvgCmd] {
    cell.get_or_init(|| parse_svg_path(d)).as_slice()
}

static CMD_CREST: OnceLock<Vec<SvgCmd>> = OnceLock::new();
static CMD_FOAM: OnceLock<Vec<SvgCmd>> = OnceLock::new();
static CMD_INNER_INK: OnceLock<Vec<SvgCmd>> = OnceLock::new();
static CMD_EDDY_INK: OnceLock<Vec<SvgCmd>> = OnceLock::new();
static CMD_SEIGAIHA_OUTER: OnceLock<Vec<SvgCmd>> = OnceLock::new();
static CMD_SEIGAIHA_MID: OnceLock<Vec<SvgCmd>> = OnceLock::new();
static CMD_SEIGAIHA_INNER: OnceLock<Vec<SvgCmd>> = OnceLock::new();

unsafe fn append_cmds_to_sink(
    sink: &windows::Win32::Graphics::Direct2D::ID2D1GeometrySink,
    cmds: &[SvgCmd],
    tx: f32,
    ty: f32,
    sx: f32,
    sy: f32,
    filled: bool,
) {
    let mut figure_open = false;
    let pt = |x: f32, y: f32| D2D_POINT_2F {
        x: tx + x * sx,
        y: ty + y * sy,
    };

    for cmd in cmds {
        match *cmd {
            SvgCmd::MoveTo(x, y) => {
                if figure_open {
                    sink.EndFigure(D2D1_FIGURE_END_OPEN);
                }
                sink.BeginFigure(
                    pt(x, y),
                    if filled {
                        D2D1_FIGURE_BEGIN_FILLED
                    } else {
                        D2D1_FIGURE_BEGIN_HOLLOW
                    },
                );
                figure_open = true;
            }
            SvgCmd::LineTo(x, y) => {
                if figure_open {
                    sink.AddLine(pt(x, y));
                }
            }
            SvgCmd::CubicTo(x1, y1, x2, y2, x3, y3) => {
                if figure_open {
                    sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                        point1: pt(x1, y1),
                        point2: pt(x2, y2),
                        point3: pt(x3, y3),
                    });
                }
            }
            SvgCmd::QuadTo(x1, y1, x2, y2) => {
                if figure_open {
                    sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT {
                        point1: pt(x1, y1),
                        point2: pt(x2, y2),
                    });
                }
            }
            SvgCmd::Close => {
                if figure_open {
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                    figure_open = false;
                }
            }
        }
    }
    if figure_open {
        sink.EndFigure(if filled {
            D2D1_FIGURE_END_CLOSED
        } else {
            D2D1_FIGURE_END_OPEN
        });
    }
}

unsafe fn build_d2d_geometry_from_cmds(
    factory: &ID2D1Factory1,
    cmds: &[SvgCmd],
    tx: f32,
    ty: f32,
    sx: f32,
    sy: f32,
    filled: bool,
) -> Option<ID2D1PathGeometry> {
    if cmds.is_empty() {
        return None;
    }
    let geo = factory.CreatePathGeometry().ok()?;
    let sink = geo.Open().ok()?;
    append_cmds_to_sink(&sink, cmds, tx, ty, sx, sy, filled);
    let _ = sink.Close();
    Some(geo.into())
}

/// Builds a smooth flowing cubic-Bézier wave ribbon (either filled to `bottom_y` or open contour stroke).
unsafe fn build_wave_ribbon(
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

    let steps = (((x1 - x0) / 14.0).ceil() as usize).clamp(4, 64);
    let dx = (x1 - x0) / steps as f32;
    let k = std::f32::consts::TAU / wavelength.max(16.0);

    let sample_y = |x: f32| -> f32 {
        let t = (x - x0) * k - phase;
        // Asymmetric trochoidal Ukiyo-e swell (sharper crests, broader troughs)
        base_y - amp * (t.sin() + 0.26 * (2.0 * t - 0.6).sin())
    };
    let sample_dy = |x: f32| -> f32 {
        let t = (x - x0) * k - phase;
        -amp * k * (t.cos() + 0.52 * (2.0 * t - 0.6).cos())
    };

    let y_start = sample_y(x0);
    if filled {
        sink.BeginFigure(D2D_POINT_2F { x: x0, y: bottom_y }, D2D1_FIGURE_BEGIN_FILLED);
        sink.AddLine(D2D_POINT_2F { x: x0, y: y_start });
    } else {
        sink.BeginFigure(D2D_POINT_2F { x: x0, y: y_start }, D2D1_FIGURE_BEGIN_HOLLOW);
    }

    for s in 0..steps {
        let xa = x0 + s as f32 * dx;
        let xb = x0 + (s + 1) as f32 * dx;
        let ya = sample_y(xa);
        let yb = sample_y(xb);
        let dya = sample_dy(xa);
        let dyb = sample_dy(xb);
        let third = dx / 3.0;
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

/// Renders an animated, SVG-path-driven Ukiyo-e (浮世绘) flowing-water vector progress bar
/// directly on Direct2D hardware at full HiDPI sharpness.
pub unsafe fn draw_ukiyoe_wave_progress(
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
    let r = (h * 0.5).min(12.0);
    let frac = progress.clamp(0.0, 1.0);

    // Theme-harmonized Edo woodblock inks (Prussian blue / indigo / warm washi ivory)
    let (trough_bg, seigaiha_col, deep_start, deep_end, ink_outline, foam_ivory) = if p.dark {
        (
            rgba(10, 22, 40, 0.86),
            rgba(148, 197, 232, 0.13),
            rgba(12, 46, 94, 0.92),
            rgba(26, 92, 152, 0.92),
            rgba(6, 20, 42, 0.88),
            rgba(255, 250, 240, 0.96),
        )
    } else {
        (
            rgba(241, 236, 224, 0.94), // Washi paper trough
            rgba(29, 78, 128, 0.14),   // Indigo Seigaiha print
            rgba(18, 61, 115, 0.90),   // Prussian indigo back swell
            rgba(38, 114, 176, 0.92),
            rgba(14, 38, 72, 0.82),    // Edo sumi-indigo contour
            rgba(255, 252, 245, 0.98), // Washi white foam
        )
    };

    // Clip all layered vector geometry cleanly to the capsule track
    let rr = D2D1_ROUNDED_RECT {
        rect: track,
        radiusX: r,
        radiusY: r,
    };
    let mask = factory.CreateRoundedRectangleGeometry(&rr).ok();
    let pushed = if let Some(ref geo) = mask {
        let params = D2D1_LAYER_PARAMETERS1 {
            contentBounds: track,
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

    // Layer 0: Trough bed + Edo Seigaiha (青海波) SVG concentric wave background watermark
    brush.SetColor(&trough_bg);
    dc.FillRoundedRectangle(&rr, brush);

    // Batch ALL Edo Seigaiha (青海波) concentric arcs into ONE single ID2D1PathGeometry!
    brush.SetColor(&seigaiha_col);
    if let Ok(seigaiha_geo) = factory.CreatePathGeometry() {
        if let Ok(sink) = seigaiha_geo.Open() {
            let tile_w = 22.0f32;
            let tile_sx = tile_w / 24.0;
            let tile_sy = (h * 0.56) / 12.0;
            let cols = ((w / tile_w).ceil() as i32) + 2;
            let arcs = [
                cached_svg(&CMD_SEIGAIHA_OUTER, SVG_SEIGAIHA_OUTER),
                cached_svg(&CMD_SEIGAIHA_MID, SVG_SEIGAIHA_MID),
                cached_svg(&CMD_SEIGAIHA_INNER, SVG_SEIGAIHA_INNER),
            ];
            for row in 0..2 {
                let row_y = track.top + if row == 0 { h * 0.18 } else { h * 0.52 };
                let row_off = if row == 1 { tile_w * 0.5 } else { 0.0 };
                for c in -1..cols {
                    let tx = track.left + c as f32 * tile_w + row_off;
                    for cmds in arcs {
                        append_cmds_to_sink(&sink, cmds, tx, row_y, tile_sx, tile_sy, false);
                    }
                }
            }
            let _ = sink.Close();
            dc.DrawGeometry(&seigaiha_geo, brush, 0.85, None);
        }
    }

    // Active progress head X (reserve slight visual minimum while active so wave crest is always alive)
    let fill_w = (w * frac.max(0.03)).min(w);
    let head_x = track.left + fill_w;

    // Layer 1: Deep Prussian Indigo parallax back swell (远浪)
    let back_end = (head_x + 12.0).min(track.right);
    if let Some(back_geo) = build_wave_ribbon(
        factory,
        track.left - 2.0,
        back_end,
        track.top + h * 0.34,
        track.bottom + 2.0,
        h * 0.13,
        64.0,
        phase * 0.68 + 1.2,
        true,
    ) {
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: deep_start,
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: deep_end,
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
                endPoint: D2D_POINT_2F { x: back_end, y: track.bottom },
            };
            if let Ok(gbrush) = dc.CreateLinearGradientBrush(&props, None, &coll) {
                dc.FillGeometry(&back_geo, &gbrush, None);
            }
        }
    }

    // Layer 2: Foreground surging Ukiyo-e main wave body (主浪)
    let crest_w = (h * 1.65).clamp(24.0, 42.0);
    let body_end = (head_x - crest_w * 0.25).max(track.left + 2.0);
    if let Some(main_geo) = build_wave_ribbon(
        factory,
        track.left - 2.0,
        (head_x + 2.0).min(track.right),
        track.top + h * 0.46,
        track.bottom + 2.0,
        h * 0.16,
        52.0,
        phase,
        true,
    ) {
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
                startPoint: D2D_POINT_2F { x: track.left, y: track.top },
                endPoint: D2D_POINT_2F { x: head_x, y: track.bottom },
            };
            if let Ok(gbrush) = dc.CreateLinearGradientBrush(&props, None, &coll) {
                dc.FillGeometry(&main_geo, &gbrush, None);
            }
        }
    }

    // Layer 3: Woodblock parallel flowing water striations (浮世绘木版水流纹)
    let striation_specs = [
        (0.47f32, 0.16f32, 52.0f32, 0.0f32, foam_ivory, 1.35f32),
        (0.65f32, 0.12f32, 48.0f32, 0.55f32, rgba(255, 250, 240, 0.52), 1.0f32),
        (0.81f32, 0.09f32, 44.0f32, 1.15f32, rgba(12, 34, 68, 0.45), 1.0f32),
    ];
    for (y_ratio, amp_ratio, wl, p_off, col, sw) in striation_specs {
        if let Some(line_geo) = build_wave_ribbon(
            factory,
            track.left - 2.0,
            body_end + 8.0,
            track.top + h * y_ratio,
            track.bottom,
            h * amp_ratio,
            wl,
            phase + p_off,
            false,
        ) {
            brush.SetColor(&col);
            dc.DrawGeometry(&line_geo, brush, sw, None);
        }
    }

    // Layer 4: Hokusai Great Wave curling crest + ivory claw-foam SVG motif riding the leading edge!
    let bob = (phase * 1.35).sin() * 1.15;
    let crest_sx = crest_w / 44.0;
    let crest_sy = (h * 0.96) / 24.0;
    let crest_tx = (head_x - crest_w * 0.72).max(track.left - crest_w * 0.25);
    let crest_ty = track.top + h * 0.05 + bob;

    if let Some(crest_geo) = build_d2d_geometry_from_cmds(
        factory,
        cached_svg(&CMD_CREST, SVG_GREAT_WAVE_CREST),
        crest_tx,
        crest_ty,
        crest_sx,
        crest_sy,
        true,
    ) {
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: p.accent_mid,
            },
            D2D1_GRADIENT_STOP {
                position: 0.65,
                color: p.accent_end,
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: deep_start,
            },
        ];
        if let Ok(coll) = ID2D1RenderTarget::CreateGradientStopCollection(
            dc,
            &stops,
            D2D1_GAMMA_2_2,
            D2D1_EXTEND_MODE_CLAMP,
        ) {
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: D2D_POINT_2F { x: crest_tx, y: crest_ty },
                endPoint: D2D_POINT_2F {
                    x: crest_tx + crest_w,
                    y: track.bottom,
                },
            };
            if let Ok(gbrush) = dc.CreateLinearGradientBrush(&props, None, &coll) {
                dc.FillGeometry(&crest_geo, &gbrush, None);
            }
        }
        brush.SetColor(&ink_outline);
        dc.DrawGeometry(&crest_geo, brush, 0.95, None);
    }

    // Inner woodblock ink lines inside the curling wave hook
    brush.SetColor(&rgba(255, 250, 240, 0.68));
    for inner_cmds in [
        cached_svg(&CMD_INNER_INK, SVG_WAVE_INNER_INK),
        cached_svg(&CMD_EDDY_INK, SVG_WAVE_EDDY_INK),
    ] {
        if let Some(geo) = build_d2d_geometry_from_cmds(
            factory,
            inner_cmds,
            crest_tx,
            crest_ty,
            crest_sx,
            crest_sy,
            false,
        ) {
            dc.DrawGeometry(&geo, brush, 0.9, None);
        }
    }

    // White ivory claw-foam gripping the curling wave tip
    if let Some(foam_geo) = build_d2d_geometry_from_cmds(
        factory,
        cached_svg(&CMD_FOAM, SVG_WAVE_CLAW_FOAM),
        crest_tx,
        crest_ty,
        crest_sx,
        crest_sy,
        true,
    ) {
        brush.SetColor(&foam_ivory);
        dc.FillGeometry(&foam_geo, brush, None);
        brush.SetColor(&ink_outline);
        dc.DrawGeometry(&foam_geo, brush, 0.75, None);
    }

    // Animated leaping woodblock foam droplets ahead of the curling crest (飞沫水珠)
    let drops: [(f32, f32, f32, f32); 5] = [
        (0.88, 0.20, 1.85, 0.0),
        (1.02, 0.34, 1.45, 0.9),
        (0.95, 0.54, 1.25, 1.8),
        (1.12, 0.26, 1.10, 2.5),
        (1.07, 0.64, 0.95, 3.3),
    ];
    for (ox, oy, rad, dp) in drops {
        let drift_x = (phase * 1.4 + dp).cos() * 2.2;
        let drift_y = (phase * 1.7 + dp).sin() * 1.6;
        let cx = crest_tx + crest_w * ox + drift_x;
        let cy = track.top + h * oy + drift_y;
        if cx > track.left + 2.0 && cx < track.right - 2.0 {
            let ell = windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: cy },
                radiusX: rad,
                radiusY: rad,
            };
            brush.SetColor(&foam_ivory);
            dc.FillEllipse(&ell, brush);
            brush.SetColor(&ink_outline);
            dc.DrawEllipse(&ell, brush, 0.55, None);
        }
    }

    if pushed {
        dc.PopLayer();
    }

    // Layer 5: Crisp woodblock outer capsule border
    brush.SetColor(&if p.dark {
        rgba(148, 197, 232, 0.34)
    } else {
        rgba(18, 52, 96, 0.32)
    });
    dc.DrawRoundedRectangle(&rr, brush, 1.0, None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_ukiyoe_svg_wave_paths_cleanly() {
        let crest = parse_svg_path(SVG_GREAT_WAVE_CREST);
        assert!(crest.len() >= 10, "Great wave crest SVG should parse all Bézier curves");
        assert!(matches!(crest.first(), Some(SvgCmd::MoveTo(_, _))));
        assert!(matches!(crest.last(), Some(SvgCmd::Close)));

        let foam = parse_svg_path(SVG_WAVE_CLAW_FOAM);
        assert!(foam.len() >= 8);
        assert!(matches!(foam.last(), Some(SvgCmd::Close)));

        let seigaiha = parse_svg_path(SVG_SEIGAIHA_OUTER);
        assert_eq!(seigaiha.len(), 3); // M + 2 cubic arcs
    }

    #[test]
    fn parses_relative_and_quadratic_svg_commands_accurately() {
        let cmds = parse_svg_path("M 10 20 l 5 -5 h 10 v 4 q 2 4 6 0 z");
        assert_eq!(
            cmds,
            vec![
                SvgCmd::MoveTo(10.0, 20.0),
                SvgCmd::LineTo(15.0, 15.0),
                SvgCmd::LineTo(25.0, 15.0),
                SvgCmd::LineTo(25.0, 19.0),
                SvgCmd::QuadTo(27.0, 23.0, 31.0, 19.0),
                SvgCmd::Close,
            ]
        );
    }
}
