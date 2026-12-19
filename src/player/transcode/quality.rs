//! Sparse, native-resolution comparisons for the offline optimizer.

use windows::Win32::Graphics::Direct3D11::{D3D11_BOX, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12;

use super::encoder::create_nv12_staging_texture;
use crate::player::decoder::{DecodedFrame, VideoColorSpace};
use crate::player::gpu::GpuContext;

const TILE: usize = 16;
const GRID: usize = 9;
const SIDE: usize = GRID * TILE;
const LUMA_BYTES: usize = SIDE * SIDE;
const SAMPLE_BYTES: usize = LUMA_BYTES + LUMA_BYTES / 2;
const TAIL: usize = GRID * GRID / 20;

pub(super) struct FrameSample {
    size: (u32, u32),
    color_space: VideoColorSpace,
    pixels: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Quality {
    pub mean_ssim: f64,
    /// Mean SSIM of the least similar 5% of tiles.
    pub worst_ssim: f64,
    /// Luma RMSE of the most distorted 5% of tiles, in 8-bit sample units.
    pub detail_rmse: f64,
    /// Mean absolute difference in 8-bit U and V sample units.
    pub chroma_mae: f64,
    /// Largest per-channel MAE within any one chroma tile.
    pub peak_chroma_mae: f64,
}

/// Start with the edges and center, then visit a different position in each
/// cell. Pair by sample ordinal so container timestamp rounding cannot move a tile.
fn tile_offset(index: usize, cross: usize, span: u32, phase: usize, step: usize) -> u32 {
    let range = span as usize - TILE;
    let offset = if phase == 0 {
        index * range / (GRID - 1)
    } else {
        let jitter = (cross * 5 + index * 7 + phase * step) % GRID;
        (index * GRID + jitter) * range / (GRID * GRID - 1)
    };
    offset as u32 & !1
}

impl FrameSample {
    pub(super) fn capture(gpu: &GpuContext, frame: &DecodedFrame, phase: usize) -> Option<Self> {
        let desc = &frame.texture_desc;
        let (width, height) = (frame.display_width, frame.display_height);
        let (x, y) = (frame.display_offset_x, frame.display_offset_y);
        if !frame.is_hw_decode
            || frame.color_space.is_hdr()
            || desc.Format != DXGI_FORMAT_NV12
            || desc.MipLevels != 1
            || desc.SampleDesc.Count != 1
            || frame.subresource_index >= desc.ArraySize
            || width.min(height) < TILE as u32
            || (x | y | width | height) & 1 != 0
            || x.checked_add(width)? > desc.Width
            || y.checked_add(height)? > desc.Height
        {
            return None;
        }

        // Pack all tiles into one small texture before the single blocking Map.
        let mut pixels = vec![0; SAMPLE_BYTES];
        unsafe {
            let staging = create_nv12_staging_texture(gpu, SIDE as u32, SIDE as u32).ok()?;
            for row in 0..GRID {
                for col in 0..GRID {
                    let left = x + tile_offset(col, row, width, phase, 4);
                    let top = y + tile_offset(row, col, height, phase, 7);
                    let region = D3D11_BOX {
                        left,
                        top,
                        front: 0,
                        right: left + TILE as u32,
                        bottom: top + TILE as u32,
                        back: 1,
                    };
                    gpu.context.CopySubresourceRegion(
                        &staging,
                        0,
                        (col * TILE) as u32,
                        (row * TILE) as u32,
                        0,
                        &frame.texture,
                        frame.subresource_index,
                        Some(&region),
                    );
                }
            }
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            gpu.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .ok()?;
            let pitch = mapped.RowPitch as usize;
            if mapped.pData.is_null() || pitch < SIDE {
                gpu.context.Unmap(&staging, 0);
                return None;
            }
            // NV12 stores SIDE Y rows followed by SIDE/2 UV rows at the same
            // pitch. Read only the valid bytes of each row while mapped.
            for (row, dst) in pixels.as_chunks_mut::<SIDE>().0.iter_mut().enumerate() {
                let src = mapped.pData.cast::<u8>().add(row * pitch);
                dst.copy_from_slice(std::slice::from_raw_parts(src, SIDE));
            }
            gpu.context.Unmap(&staging, 0);
        }
        Some(Self {
            size: (width, height),
            color_space: frame.color_space,
            pixels,
        })
    }

    pub(super) fn compare(&self, candidate: &Self) -> Option<Quality> {
        if self.size != candidate.size || self.color_space != candidate.color_space {
            return None;
        }
        let (luma, chroma) = self.pixels.split_at(LUMA_BYTES);
        let (other_luma, other_chroma) = candidate.pixels.split_at(LUMA_BYTES);
        let mut scores = [0.0; GRID * GRID];
        let mut errors = [0.0; GRID * GRID];
        let mut chroma_error = 0;
        let mut peak_chroma = 0;
        for (index, score) in scores.iter_mut().enumerate() {
            let offset = (index / GRID * SIDE + index % GRID) * TILE;
            (*score, errors[index]) = luma_metrics(&luma[offset..], &other_luma[offset..]);
            let uv_offset = (index / GRID * SIDE / 2 + index % GRID) * TILE;
            let mut u = 0;
            let mut v = 0;
            for row in 0..TILE / 2 {
                for col in (0..TILE).step_by(2) {
                    let pos = uv_offset + row * SIDE + col;
                    u += u32::from(chroma[pos].abs_diff(other_chroma[pos]));
                    v += u32::from(chroma[pos + 1].abs_diff(other_chroma[pos + 1]));
                }
            }
            peak_chroma = peak_chroma.max(u).max(v);
            chroma_error += u + v;
        }
        scores.sort_unstable_by(f64::total_cmp);
        errors.sort_unstable_by(|a, b| b.total_cmp(a));
        Some(Quality {
            mean_ssim: scores.iter().sum::<f64>() / scores.len() as f64,
            worst_ssim: scores[..TAIL].iter().sum::<f64>() / TAIL as f64,
            detail_rmse: (errors[..TAIL].iter().sum::<f64>() / TAIL as f64).sqrt(),
            chroma_mae: f64::from(chroma_error) / chroma.len() as f64,
            peak_chroma_mae: f64::from(peak_chroma) / (TILE * TILE / 4) as f64,
        })
    }
}

/// Uniform-window SSIM and MSE share the same population moments.
fn luma_metrics(reference: &[u8], candidate: &[u8]) -> (f64, f64) {
    const C1: f64 = (0.01 * 255.0) * (0.01 * 255.0);
    const C2: f64 = (0.03 * 255.0) * (0.03 * 255.0);
    let (mut sum_a, mut sum_b) = (0, 0);
    let (mut sum_aa, mut sum_bb, mut sum_ab) = (0, 0, 0);
    for row in 0..TILE {
        for col in 0..TILE {
            let index = row * SIDE + col;
            let a = u32::from(reference[index]);
            let b = u32::from(candidate[index]);
            sum_a += a;
            sum_b += b;
            sum_aa += a * a;
            sum_bb += b * b;
            sum_ab += a * b;
        }
    }
    let count = (TILE * TILE) as f64;
    let mean_a = f64::from(sum_a) / count;
    let mean_b = f64::from(sum_b) / count;
    let var_a = f64::from(sum_aa) / count - mean_a * mean_a;
    let var_b = f64::from(sum_bb) / count - mean_b * mean_b;
    let covariance = f64::from(sum_ab) / count - mean_a * mean_b;
    let luminance = (2.0 * mean_a * mean_b + C1) / (mean_a * mean_a + mean_b * mean_b + C1);
    let ssim = luminance * (2.0 * covariance + C2) / (var_a + var_b + C2);
    let mse = f64::from(sum_aa + sum_bb - 2 * sum_ab) / count;
    (ssim, mse)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> FrameSample {
        FrameSample {
            size: (1920, 1080),
            color_space: VideoColorSpace::Bt709Studio,
            pixels: (0..SAMPLE_BYTES).map(|i| i as u8).collect(),
        }
    }

    #[test]
    fn identical_samples_match_but_different_apertures_or_ranges_are_incomparable() {
        let source = sample();
        let mut other = sample();
        let result = source.compare(&other).unwrap();
        assert_eq!(result.mean_ssim, 1.0);
        assert_eq!(result.worst_ssim, 1.0);
        assert_eq!(result.detail_rmse, 0.0);
        assert_eq!(result.chroma_mae, 0.0);
        assert_eq!(result.peak_chroma_mae, 0.0);
        other.size.1 = 1088;
        assert!(source.compare(&other).is_none());
        other.size = source.size;
        other.color_space = VideoColorSpace::Bt709Full;
        assert!(source.compare(&other).is_none());
    }

    #[test]
    fn sample_phases_cover_new_even_positions_inside_the_aperture() {
        for span in [16, 18, 720, 1080, 2160, 4096] {
            for phase in 0..9 {
                for index in 0..GRID {
                    for cross in 0..GRID {
                        for step in [4, 7] {
                            let pos = tile_offset(index, cross, span, phase, step);
                            assert_eq!(pos % 2, 0);
                            assert!(pos + TILE as u32 <= span);
                        }
                    }
                }
            }
        }
        let mut points: Vec<_> = (1..9).map(|p| tile_offset(4, 4, 3840, p, 4)).collect();
        points.sort_unstable();
        points.dedup();
        assert_eq!(points.len(), 8);
    }

    #[test]
    fn single_tile_damage_is_visible_even_when_the_mean_is_good() {
        let source = sample();
        let mut other = sample();
        for row in 0..TILE {
            other.pixels[row * SIDE..row * SIDE + TILE].fill(128);
        }
        for row in 0..TILE / 2 {
            for col in (0..TILE).step_by(2) {
                other.pixels[LUMA_BYTES + row * SIDE + col] ^= 16;
            }
        }
        let result = source.compare(&other).unwrap();
        assert!(result.mean_ssim > 0.98 && result.worst_ssim < 0.8);
        assert!(result.detail_rmse > 30.0);
        assert!(result.chroma_mae < 0.1);
        assert_eq!(result.peak_chroma_mae, 16.0);
    }

    #[test]
    fn lower_tail_detects_a_small_patch_of_lost_detail() {
        let source = sample();
        let mut other = sample();
        for line in other.pixels.as_chunks_mut::<SIDE>().0.iter_mut().take(TILE) {
            line[..5 * TILE].fill(128);
        }
        let result = source.compare(&other).unwrap();
        assert!(result.mean_ssim > 0.93 && result.mean_ssim < 0.95);
        assert!(result.worst_ssim < 0.1);
        assert_eq!(result.chroma_mae, 0.0);
    }

    #[test]
    fn chroma_only_change_is_visible_even_with_identical_luma() {
        let source = sample();
        let mut other = sample();
        for u in other.pixels[LUMA_BYTES..].iter_mut().step_by(2) {
            *u ^= 16;
        }
        let result = source.compare(&other).unwrap();
        assert_eq!(result.mean_ssim, 1.0);
        assert_eq!(result.chroma_mae, 8.0);
    }
}
