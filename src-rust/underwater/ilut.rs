//! Integer tetrahedral interpolation of the neural model's 17³ RGB grid.
//! The third channel varies fastest. Signed deltas truncate toward zero.

use rayon::prelude::*;

const BLOCK_BYTES: usize = 4096 * 3;
const STEP: usize = 16;
pub(super) const EDGE: usize = 17;
pub(super) const ENTRIES: usize = EDGE * EDGE * EDGE;

#[derive(Clone, Debug)]
pub(crate) struct IntegerLut {
    table: Vec<[u8; 3]>,
}

impl IntegerLut {
    pub(crate) fn new() -> Self {
        Self {
            table: vec![[0; 3]; ENTRIES],
        }
    }

    #[cfg(all(
        feature = "underwater-ai",
        any(test, all(feature = "gpu", feature = "media"))
    ))]
    pub(super) fn entries(&self) -> &[[u8; 3]] {
        &self.table
    }

    pub(crate) fn update_grid(&mut self, mut value: impl FnMut(usize) -> [u8; 3]) {
        for (index, entry) in self.table.iter_mut().enumerate() {
            *entry = value(index);
        }
    }

    /// Apply a neural RGB grid in place, retaining one allocation per session.
    pub(crate) fn apply_rgb8(&self, pixels: &mut [u8]) {
        let apply_block = |block: &mut [u8]| {
            for pixel in block.chunks_exact_mut(3) {
                let result = self.interpolate([pixel[0], pixel[1], pixel[2]]);
                pixel.copy_from_slice(&result);
            }
        };
        if pixels.len() < BLOCK_BYTES * 2 {
            apply_block(pixels);
        } else {
            pixels.par_chunks_mut(BLOCK_BYTES).for_each(apply_block);
        }
    }

    #[inline]
    fn interpolate(&self, input: [u8; 3]) -> [u8; 3] {
        let [x, y, z] = input.map(|value| usize::from(value) / STEP);
        let [dx, dy, dz] = input.map(|value| i32::from(value) % STEP as i32);
        let origin = (x * EDGE + y) * EDGE + z;
        let sx = EDGE * EDGE;
        let sy = EDGE;
        let (first_offset, second_offset, fractions) = if dx > dy {
            if dy > dz {
                (sx, sx + sy, [dx, dy, dz])
            } else if dx > dz {
                (sx, sx + 1, [dx, dz, dy])
            } else {
                (1, sx + 1, [dz, dx, dy])
            }
        } else if dx > dz {
            (sy, sx + sy, [dy, dx, dz])
        } else if dy > dz {
            (sy, sy + 1, [dy, dz, dx])
        } else {
            (1, sy + 1, [dz, dy, dx])
        };
        let a = self.table[origin];
        let b = self.table[origin + first_offset];
        let c = self.table[origin + second_offset];
        let d = self.table[origin + sx + sy + 1];
        std::array::from_fn(|channel| {
            let delta = (i32::from(b[channel]) - i32::from(a[channel])) * fractions[0]
                + (i32::from(c[channel]) - i32::from(b[channel])) * fractions[1]
                + (i32::from(d[channel]) - i32::from(c[channel])) * fractions[2];
            // Constant signed division is optimized without changing truncation
            // toward zero. A plain arithmetic shift would round negatives down.
            (i32::from(a[channel]) + delta / STEP as i32).clamp(0, 255) as u8
        })
    }

    /// Stable test identity for the retained verified lookup allocation.
    #[cfg(all(test, feature = "underwater-ai"))]
    pub(super) fn allocation_identity(&self) -> usize {
        self.table.as_ptr() as usize
    }

    /// Independent scalar reference used by CPU and GPU comparisons.
    #[cfg(test)]
    pub(crate) fn sample(&self, input: [u8; 3]) -> [u8; 3] {
        let base = input.map(|v| usize::from(v) / STEP);
        let fraction = input.map(|v| i32::from(v) % STEP as i32);
        let [dx, dy, dz] = fraction;
        // Strict comparisons preserve the native shader's tie branches. On a
        // tetrahedron boundary the common edge still yields the same value.
        let order = if dx > dy {
            if dy > dz {
                [0, 1, 2]
            } else if dx > dz {
                [0, 2, 1]
            } else {
                [2, 0, 1]
            }
        } else if dx > dz {
            [1, 0, 2]
        } else if dy > dz {
            [1, 2, 0]
        } else {
            [2, 1, 0]
        };
        let value = |p: [usize; 3]| {
            let p = p.map(|v| v.min(EDGE - 1));
            self.table[(p[0] * EDGE + p[1]) * EDGE + p[2]]
        };
        let first = value(base);
        let mut previous = first;
        let mut corner = base;
        let mut delta = [0_i32; 3];
        for axis in order {
            corner[axis] += 1;
            let next = value(corner);
            for channel in 0..3 {
                delta[channel] +=
                    (i32::from(next[channel]) - i32::from(previous[channel])) * fraction[axis];
            }
            previous = next;
        }
        std::array::from_fn(|channel| {
            // Division truncates toward zero, including negative deltas. Moving
            // `first * step` into the numerator changes that contract.
            (i32::from(first[channel]) + delta[channel] / STEP as i32).clamp(0, 255) as u8
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(entry: impl Fn(usize, usize, usize) -> [u8; 3]) -> IntegerLut {
        let mut lut = IntegerLut::new();
        lut.update_grid(|i| entry(i / (EDGE * EDGE), i / EDGE % EDGE, i % EDGE));
        lut
    }

    fn nonlinear_table() -> IntegerLut {
        fixture(|x, y, z| {
            [
                ((x * 73 + y * 151 + z * 29) ^ (x * y * 11)) as u8,
                ((x * 113 + y * 17 + z * 197) ^ (y * z * 7)) as u8,
                ((x * 23 + y * 199 + z * 61) ^ (x * z * 13)) as u8,
            ]
        })
    }

    #[test]
    fn optimized_grid_matches_scalar_all_fractions_and_edges() {
        let step = STEP;
        let lut = nonlinear_table();
        let last_base = 256 / step - 1;
        for base in [[0, 0, 0], [1, last_base, 2], [last_base; 3]] {
            let mut inputs = Vec::new();
            for dx in 0..step {
                for dy in 0..step {
                    for dz in 0..step {
                        inputs.extend(
                            [
                                base[0] * step + dx,
                                base[1] * step + dy,
                                base[2] * step + dz,
                            ]
                            .map(|v| v as u8),
                        );
                    }
                }
            }
            let mut actual = inputs.clone();
            lut.apply_rgb8(&mut actual);
            for (input, output) in inputs.chunks_exact(3).zip(actual.chunks_exact(3)) {
                let rgb = [input[0], input[1], input[2]];
                assert_eq!(output, lut.sample(rgb), "input{rgb:?}");
            }
        }
    }

    #[test]
    fn bounded_vertex_changes_do_not_amplify_in_integer_interpolation() {
        // Each tetrahedron has nonnegative integer weights totaling the step.
        // The sampler is monotone in every vertex and commutes with a uniform
        // integer offset, even with signed truncation. Thus a per-vertex bound
        // also bounds every sampled channel; exercise ties and negative slopes.
        let step = STEP;
        let original = nonlinear_table();
        let mut changed = original.clone();
        for (index, entry) in changed.table.iter_mut().enumerate() {
            for (channel, value) in entry.iter_mut().enumerate() {
                *value = if (index + channel) % 2 == 0 {
                    value.saturating_add(1)
                } else {
                    value.saturating_sub(1)
                };
            }
        }
        let last_base = 256 / step - 1;
        let mut different = 0;
        for base in [[0, 0, 0], [1, last_base, 2], [last_base; 3]] {
            let mut first = Vec::new();
            for dx in 0..step {
                for dy in 0..step {
                    for dz in 0..step {
                        first.extend(
                            [
                                base[0] * step + dx,
                                base[1] * step + dy,
                                base[2] * step + dz,
                            ]
                            .map(|value| value as u8),
                        );
                    }
                }
            }
            let mut second = first.clone();
            original.apply_rgb8(&mut first);
            changed.apply_rgb8(&mut second);
            for (index, (&first, &second)) in first.iter().zip(&second).enumerate() {
                let delta = first.abs_diff(second);
                assert!(
                    delta <= 1,
                    "step {step}, base {base:?}, channel {index}: {delta}"
                );
                different += usize::from(delta != 0);
            }
        }
        assert!(
            different > 0,
            "step {step}: fixture must alter sampled colors"
        );
    }

    #[test]
    fn bulk_application_matches_scalar_across_block_tails() {
        let lut = nonlinear_table();
        for count in [0, 1, 4095, 4096, 4097, 8192, 12301] {
            let input: Vec<u8> = (0..count)
                .flat_map(|i| [i as u8, (i * 71 + 43) as u8, (i * 13 + 97) as u8])
                .collect();
            let mut actual = input.clone();
            lut.apply_rgb8(&mut actual);
            for (rgb, output) in input.chunks_exact(3).zip(actual.chunks_exact(3)) {
                assert_eq!(
                    output,
                    lut.sample([rgb[0], rgb[1], rgb[2]]),
                    "count{count}, input{rgb:?}"
                );
            }
        }
    }

    #[test]
    #[ignore = "exhaustive 24-bit color-domain qualification; run explicitly in release mode"]
    fn exhaustive_optimized_grids_match_scalar_byte_domain() {
        let lut = nonlinear_table();
        for r in 0..=255_u8 {
            let input: Vec<u8> = (0..=255_u8)
                .flat_map(|g| (0..=255_u8).flat_map(move |b| [r, g, b]))
                .collect();
            let mut actual = input.clone();
            lut.apply_rgb8(&mut actual);
            for (rgb, output) in input.chunks_exact(3).zip(actual.chunks_exact(3)) {
                assert_eq!(output, lut.sample([rgb[0], rgb[1], rgb[2]]), "input{rgb:?}");
            }
        }
    }

    #[test]
    #[ignore = "performance diagnostic; run serially in release mode with --nocapture"]
    fn benchmark_integer_lut_application() {
        use std::{hint::black_box, time::Instant};
        let step = STEP;
        let lut = nonlinear_table();
        for (width, height) in [(1280, 640), (2560, 1280)] {
            let input: Vec<u8> = (0..width * height)
                .flat_map(|i| [i as u8, (i * 71 + 43) as u8, (i * 13 + 97) as u8])
                .collect();
            let mut pixels = input.clone();
            for optimized in [false, true] {
                let mut times = Vec::new();
                for round in 0..13 {
                    pixels.copy_from_slice(&input);
                    let start = Instant::now();
                    if optimized {
                        lut.apply_rgb8(&mut pixels);
                    } else {
                        // The previous AquaVision loop, including its Rayon granularity.
                        pixels.par_chunks_exact_mut(3).for_each(|rgb| {
                            rgb.copy_from_slice(&lut.sample([rgb[0], rgb[1], rgb[2]]));
                        });
                    }
                    black_box(&pixels);
                    if round >= 3 {
                        times.push(start.elapsed().as_secs_f64() * 1000.0);
                    }
                }
                times.sort_by(f64::total_cmp);
                println!(
                    "{}",
                    serde_json::json!({"benchmark":"integer_lut", "step":step,"width":width,"height":height,"optimized":optimized,"median_ms":times[times.len()/2],"samples_ms":times})
                );
            }
        }
    }

    #[test]
    fn independent_affine_table_preserves_channel_order_and_all_six_regions() {
        let lut = fixture(|x, y, z| [(x * 12) as u8, (y * 8) as u8, (z * 4) as u8]);
        for input in [
            [11, 10, 9],
            [11, 9, 10],
            [10, 9, 11],
            [10, 11, 9],
            [9, 11, 10],
            [9, 10, 11],
            [12, 12, 12],
            [255, 255, 255],
        ] {
            assert_eq!(
                lut.sample(input),
                [
                    (u16::from(input[0]) * 3 / 4) as u8,
                    input[1] / 2,
                    input[2] / 4
                ]
            );
        }
    }

    #[test]
    fn negative_interpolation_truncates_delta_before_adding_origin() {
        let lut = fixture(|x, _, _| [255 - x as u8; 3]);
        assert_eq!(lut.sample([1, 0, 0]), [255; 3]);
        assert_eq!(lut.sample([17, 0, 0]), [254; 3]);
    }
}
