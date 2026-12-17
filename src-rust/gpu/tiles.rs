//! Compact certificates of fully opaque interpolation footprints.
//! Only 8-bit YUV already uses hardware filtering inside the source mask.
//! RGB and ten-bit samples must keep their explicit interpolation.

use super::GpuInputKind;

pub(super) fn layout(
    input: GpuInputKind,
    sizes: [Option<(usize, usize)>; 2],
    mut bytes: u64,
    limit: u64,
) -> ([u32; 2], u64) {
    let mut offsets = [u32::MAX; 2];
    if matches!(input, GpuInputKind::Yuv420 | GpuInputKind::Nv12) {
        for (index, size) in sizes.into_iter().enumerate() {
            if let Some((width, height)) = size {
                let extra = interior_words(width, height) as u64 * 4;
                // Keep the exact boundary path if the base masks use the
                // remaining binding capacity. Offsets exclude the vec4 header.
                if bytes + extra <= limit {
                    offsets[index] = ((bytes - 16) / 4) as u32;
                    bytes += extra;
                }
            }
        }
    }
    (offsets, bytes)
}

const TILE: usize = 16;
fn interior_words(width: usize, height: usize) -> usize {
    (width.div_ceil(TILE) * height.div_ceil(TILE)).div_ceil(32)
}

// At an even tile origin x the leftmost centered chroma cell covers
// x-2 and x-1. Just below x+TILE the rightmost cell can cover x+TILE
// and x+TILE+1. This halo also contains the left-sited and luma taps.
pub(super) fn opaque_tiles(weights: &[f32], width: usize, height: usize) -> Vec<u32> {
    let mut words = vec![0; interior_words(width, height)];
    for y in (0..height).step_by(TILE) {
        for x in (0..width).step_by(TILE) {
            let start = x.saturating_sub(2);
            let end = (x + TILE + 2).min(width);
            if (y.saturating_sub(2)..(y + TILE + 2).min(height)).all(|row| {
                weights[row * width + start..row * width + end]
                    .iter()
                    .all(|&w| w == 1.0)
            }) {
                let tile = (y / TILE) * width.div_ceil(TILE) + x / TILE;
                words[tile / 32] |= 1 << (tile % 32);
            }
        }
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_tiles_cannot_exclude_previously_supported_masks() {
        let sizes = [Some((3840, 3840)); 2];
        let base = super::super::mask_buffer_layout(sizes).bytes;
        let limit = 128 * 1024 * 1024;
        for input in [
            GpuInputKind::Rgb,
            GpuInputKind::Yuv10 {
                interleaved: [true, false],
            },
        ] {
            assert_eq!(layout(input, sizes, base, limit), ([u32::MAX; 2], base));
        }
        for input in [GpuInputKind::Yuv420, GpuInputKind::Nv12] {
            assert_eq!(layout(input, sizes, base, base), ([u32::MAX; 2], base));
            let (offsets, total) = layout(input, sizes, base, limit);
            assert_eq!(total, base + 2 * 7200);
            assert_eq!(
                offsets,
                [((base - 16) / 4) as u32, ((base - 16 + 7200) / 4) as u32]
            );
        }
    }

    #[test]
    fn tile_includes_feather_and_chroma_neighbors_on_both_sides() {
        let (w, h) = (35, 33);
        let mut weights = vec![1.; w * h];
        assert_eq!(opaque_tiles(&weights, w, h), [0x1ff]);
        for y in 0..h {
            for x in 0..w {
                weights[y * w + x] = if x % 2 == 0 { 0. } else { 0.99999 };
                let middle = opaque_tiles(&weights, w, h)[0] & (1 << 4);
                assert_eq!(middle == 0, (14..34).contains(&x) && (14..34).contains(&y));
                weights[y * w + x] = 1.;
            }
        }
        // The final tile is only one pixel wide, in a second word.
        let mut row = vec![1.; 513];
        row[510] = 0.;
        assert_eq!(opaque_tiles(&row, 513, 1), [0x7fff_ffff, 0]);
    }
}
