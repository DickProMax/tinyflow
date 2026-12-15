use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC;

use crate::config::ScaleMode;
use crate::player::decoder::DecodedFrame;

#[allow(clippy::too_many_arguments)]
pub(super) fn compute_frame_layout(
    frame: &DecodedFrame,
    desc: &D3D11_TEXTURE2D_DESC,
    dst_w: u32,
    dst_h: u32,
    mode: ScaleMode,
    cover_offset_x: u8,
    cover_offset_y: u8,
    even_align: bool,
) -> (RECT, RECT) {
    let max_w = if even_align {
        (desc.Width & !1).max(2)
    } else {
        desc.Width.max(2)
    };
    let max_h = if even_align {
        (desc.Height & !1).max(2)
    } else {
        desc.Height.max(2)
    };
    let ox = frame.display_offset_x.min(max_w.saturating_sub(2));
    let oy = frame.display_offset_y.min(max_h.saturating_sub(2));
    let sw = frame.display_width.min(max_w.saturating_sub(ox)).max(2);
    let sh = frame.display_height.min(max_h.saturating_sub(oy)).max(2);
    let par = (frame.par_num.max(1) as f64) / (frame.par_den.max(1) as f64);
    let (mut src, dst) = compute_layout_rects_par(
        ox,
        oy,
        sw,
        sh,
        par,
        dst_w,
        dst_h,
        mode,
        cover_offset_x,
        cover_offset_y,
        even_align,
    );
    if even_align {
        clamp_even_to_texture(&mut src, max_w as i32, max_h as i32);
    }
    (src, dst)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn compute_layout_rects_par(
    offset_x: u32,
    offset_y: u32,
    src_w: u32,
    src_h: u32,
    par: f64,
    dst_w: u32,
    dst_h: u32,
    mode: ScaleMode,
    cover_offset_x: u8,
    cover_offset_y: u8,
    even_align: bool,
) -> (RECT, RECT) {
    let sw = src_w.max(2) as f64;
    let sh = src_h.max(2) as f64;
    let dw = dst_w.max(2) as f64;
    let dh = dst_h.max(2) as f64;
    let ox = offset_x as i32;
    let oy = offset_y as i32;
    let src_ar = (sw * par) / sh;
    let dst_ar = dw / dh;

    let (mut src, dst) = match mode {
        ScaleMode::Stretch => (
            RECT {
                left: ox,
                top: oy,
                right: ox + src_w as i32,
                bottom: oy + src_h as i32,
            },
            RECT {
                left: 0,
                top: 0,
                right: dst_w as i32,
                bottom: dst_h as i32,
            },
        ),
        ScaleMode::Cover => {
            if src_ar > dst_ar {
                let crop_w = ((sh * dst_ar / par).round() as i32).clamp(2, src_w as i32);
                let extra_w = (src_w as i32 - crop_w).max(0);
                let frac = (cover_offset_x.min(100) as f64) / 100.0;
                let left = ox + ((extra_w as f64 * frac).round() as i32).clamp(0, extra_w);
                (
                    RECT {
                        left,
                        top: oy,
                        right: (left + crop_w).min(ox + src_w as i32),
                        bottom: oy + src_h as i32,
                    },
                    RECT {
                        left: 0,
                        top: 0,
                        right: dst_w as i32,
                        bottom: dst_h as i32,
                    },
                )
            } else {
                let crop_h = ((sw * par / dst_ar).round() as i32).clamp(2, src_h as i32);
                let extra_h = (src_h as i32 - crop_h).max(0);
                let frac = (cover_offset_y.min(100) as f64) / 100.0;
                let top = oy + ((extra_h as f64 * frac).round() as i32).clamp(0, extra_h);
                (
                    RECT {
                        left: ox,
                        top,
                        right: ox + src_w as i32,
                        bottom: (top + crop_h).min(oy + src_h as i32),
                    },
                    RECT {
                        left: 0,
                        top: 0,
                        right: dst_w as i32,
                        bottom: dst_h as i32,
                    },
                )
            }
        }
        ScaleMode::Contain => {
            if src_ar > dst_ar {
                let out_h = ((dw / src_ar).round() as i32).clamp(2, dst_h as i32);
                let top = ((dst_h as i32 - out_h) / 2).max(0);
                (
                    RECT {
                        left: ox,
                        top: oy,
                        right: ox + src_w as i32,
                        bottom: oy + src_h as i32,
                    },
                    RECT {
                        left: 0,
                        top,
                        right: dst_w as i32,
                        bottom: (top + out_h).min(dst_h as i32),
                    },
                )
            } else {
                let out_w = ((dh * src_ar).round() as i32).clamp(2, dst_w as i32);
                let left = ((dst_w as i32 - out_w) / 2).max(0);
                (
                    RECT {
                        left: ox,
                        top: oy,
                        right: ox + src_w as i32,
                        bottom: oy + src_h as i32,
                    },
                    RECT {
                        left,
                        top: 0,
                        right: (left + out_w).min(dst_w as i32),
                        bottom: dst_h as i32,
                    },
                )
            }
        }
    };

    if even_align {
        align_even(&mut src);
    }

    (src, dst)
}

fn align_even(rc: &mut RECT) {
    rc.left &= !1;
    rc.top &= !1;
    rc.right = (rc.right & !1).max(rc.left + 2);
    rc.bottom = (rc.bottom & !1).max(rc.top + 2);
}

/// Guarantees 4:2:0 chroma-aligned `D3D11_BOX` bounds NEVER exceed `max_even_w` / `max_even_h`
/// on odd-dimensioned videos (preventing silent `CopySubresourceRegion` drops on NVIDIA/AMD GPUs!).
pub(super) fn clamp_even_to_texture(rc: &mut RECT, max_even_w: i32, max_even_h: i32) {
    let mw = (max_even_w & !1).max(2);
    let mh = (max_even_h & !1).max(2);
    rc.left = (rc.left.max(0) & !1).min(mw - 2);
    rc.top = (rc.top.max(0) & !1).min(mh - 2);
    rc.right = (rc.right & !1).clamp(rc.left + 2, mw);
    rc.bottom = (rc.bottom & !1).clamp(rc.top + 2, mh);
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_crops_wide_video_to_16_9_and_even_aligns() {
        let (src, dst) = compute_layout_rects_par(
            0,
            0,
            2560,
            1080,
            1.0,
            1920,
            1080,
            ScaleMode::Cover,
            50,
            50,
            true,
        );
        assert_eq!(dst.left, 0);
        assert_eq!(dst.top, 0);
        assert_eq!(dst.right, 1920);
        assert_eq!(dst.bottom, 1080);
        assert_eq!(src.right - src.left, 1920);
        assert_eq!(src.left, 320);
        assert_eq!(src.left % 2, 0);
        assert_eq!(src.right % 2, 0);

        // Far-left (0) and far-right (100) horizontal Cover offsets crop exact edges
        let (src_l, _) = compute_layout_rects_par(
            0,
            0,
            2560,
            1080,
            1.0,
            1920,
            1080,
            ScaleMode::Cover,
            0,
            50,
            true,
        );
        assert_eq!(src_l.left, 0);
        assert_eq!(src_l.right, 1920);

        let (src_r, _) = compute_layout_rects_par(
            0,
            0,
            2560,
            1080,
            1.0,
            1920,
            1080,
            ScaleMode::Cover,
            100,
            50,
            true,
        );
        assert_eq!(src_r.left, 640);
        assert_eq!(src_r.right, 2560);

        // Portrait 1080x1920 on 1920x1080 display: top (0), center (50), bottom (100) vertical framing
        let (p_top, _) = compute_layout_rects_par(
            0, 0, 1080, 1920, 1.0, 1920, 1080, ScaleMode::Cover, 50, 0, true,
        );
        assert_eq!(p_top.top, 0);
        assert_eq!(p_top.bottom - p_top.top, 608);

        let (p_bot, _) = compute_layout_rects_par(
            0, 0, 1080, 1920, 1.0, 1920, 1080, ScaleMode::Cover, 50, 100, true,
        );
        assert_eq!(p_bot.bottom, 1920);
        assert_eq!(p_bot.top, 1312);
    }

    #[test]
    fn odd_dimension_texture_box_never_overflows_bounds() {
        // Simulate an odd-dimensioned 3839x2159 video -> clamped strictly inside 3838x2158 even bounds
        let (mut src, _) = compute_layout_rects_par(
            1,
            1,
            3839,
            2159,
            1.0,
            3840,
            2160,
            ScaleMode::Stretch,
            50,
            50,
            true,
        );
        clamp_even_to_texture(&mut src, 3838, 2158);
        assert!(src.left >= 0 && src.left % 2 == 0);
        assert!(src.top >= 0 && src.top % 2 == 0);
        assert!(src.right <= 3838 && src.right % 2 == 0 && src.right >= src.left + 2);
        assert!(src.bottom <= 2158 && src.bottom % 2 == 0 && src.bottom >= src.top + 2);
    }

}
