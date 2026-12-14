//! The long-recording, low-pass branch of Studio's box gravity filter.

use std::f64::consts::PI;

use crate::{Error, Result};

pub(super) const WINDOW_SECS: f64 = 10.0;
const CUTOFF_HZ: f64 = 0.02;
const PADDING: usize = 6;

/// Filter the cumulative sums of already aligned and rotated gravity vectors.
///
/// Each row is one cumulative 3-axis sum, including the current observation.
/// Supply the mean interval of the original gyro batch in seconds. The output
/// retains the input row count and uses the same axes. The caller must establish
/// alignment, sample continuity and that the long-window branch applies.
///
/// This reproduces the ten-second box and bidirectional low-pass stages of
/// filter 10. Short recordings follow a separate path and are rejected.
/// This stage does not compute orientation or qualify a camera for rendering.
pub fn filter_box_gravity(
    cumulative: &[[f64; 3]],
    sample_interval_secs: f64,
) -> Result<Vec<[f64; 3]>> {
    filter_cumulative(cumulative, sample_interval_secs, |v| *v)
}

// Work directly on either a contiguous vector buffer or the integration
// track, so full-rate recordings need no second copy of their cumulative sums.
pub(super) fn filter_cumulative<T>(
    cumulative: &[T],
    sample_interval_secs: f64,
    vector: impl Fn(&T) -> [f64; 3],
) -> Result<Vec<[f64; 3]>> {
    let n = cumulative.len();
    if !sample_interval_secs.is_finite()
        || sample_interval_secs <= 0.0
        || sample_interval_secs > WINDOW_SECS * 0.5
        || n > crate::motion::MAX_MOTION_SAMPLES
    {
        return Err(Error::InvalidMedia(
            "invalid box gravity interval or sample count".into(),
        ));
    }
    if (n as f64) < WINDOW_SECS / sample_interval_secs + 3.0 || n <= PADDING {
        return Err(Error::MissingCapability(
            "gravity batch requires the separate short-recording path".into(),
        ));
    }
    if !cumulative
        .iter()
        .all(|row| vector(row).into_iter().all(f64::is_finite))
    {
        return Err(Error::InvalidMedia("non-finite cumulative gravity".into()));
    }
    let filter = LowPass::new(sample_interval_secs)?;
    let radius = ((WINDOW_SECS * 0.5) / sample_interval_secs).floor() as usize;
    let width = (2 * radius + 1) as f32;
    let mut data = Vec::new();
    data.try_reserve_exact(n + 2 * PADDING)
        .map_err(|_| Error::InvalidMedia("cannot allocate box gravity track".into()))?;

    // The worker subtracts the two cumulative endpoints in f64, then
    // normalizes in f32 and widens each component back to f64.
    data.resize(PADDING + radius, [0.0; 3]);
    for (left, right) in cumulative.iter().zip(&cumulative[2 * radius..]) {
        let (left, right) = (vector(left), vector(right));
        let mut v: [f32; 3] = std::array::from_fn(|i| (right[i] - left[i]) as f32 / width);
        let [x, y, z] = v;
        let norm = (x * x + (y * y + z * z)).sqrt();
        if !norm.is_finite() {
            return Err(Error::InvalidMedia(
                "gravity average exceeds filter range".into(),
            ));
        }
        if norm > 0.0 {
            v = v.map(|value| value / norm);
        }
        data.push(v.map(f64::from));
    }
    let first = data[PADDING + radius];
    let last = data[data.len() - 1];
    data[PADDING..PADDING + radius].fill(first);
    data.resize(PADDING + n, last);

    // Odd reflection about each endpoint. Each pass starts at its own
    // reflected edge and uses the steady-state response scaled by that row.
    for i in 1..=PADDING {
        data[PADDING - i] = reflect(data[PADDING], data[PADDING + i]);
        let end = PADDING + n - 1;
        data.push(reflect(data[end], data[end - i]));
    }
    filter.pass(&mut data);
    data.reverse();
    filter.pass(&mut data);
    data[PADDING..PADDING + n].reverse();
    data.copy_within(PADDING..PADDING + n, 0);
    data.truncate(n);
    Ok(data)
}

fn reflect(edge: [f64; 3], neighbor: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| 2.0 * edge[i] - neighbor[i])
}

struct LowPass {
    a: [f64; 3],
    b: [f64; 3],
    initial: [f64; 2],
}

impl LowPass {
    fn new(interval: f64) -> Result<Self> {
        let theta = PI * ((2.0 * CUTOFF_HZ) / (1.0 / interval));
        let (sin, cos) = theta.sin_cos();
        let pole = |angle: f64| {
            let (s, c) = angle.sin_cos();
            let scale = s.mul_add(sin, 1.0);
            (-cos / scale, (-sin * c) / scale)
        };
        let (x, y) = pole(PI / 4.0);
        let (u, v) = pole(3.0 * PI / 4.0);
        let a = [1.0, x + u, u.mul_add(x, -(v * y))];
        let gain = (theta * 0.5).sin().powi(2) / theta.sin().mul_add((PI / 4.0).sin(), 1.0);
        let b = [gain, 2.0 * gain, gain];

        // Studio solves the steady-state response via Eigen's inverse of
        // [[1+a1,-1],[a2,1]]. Preserve its pivot, reciprocal and product order.
        let multiplier = (1.0 + a[1]) / a[2];
        let bottom_left = (-1.0 - multiplier).recip();
        let bottom_right = -multiplier * bottom_left;
        let top_left = -bottom_left * a[2].recip();
        let top_right = (1.0 - bottom_right) * a[2].recip();
        let s = b[1] - b[0] * a[1];
        let t = b[2] - b[0] * a[2];
        let initial = [
            top_right.mul_add(t, top_left * s),
            bottom_right.mul_add(t, bottom_left * s),
        ];
        if !initial.iter().all(|x| x.is_finite()) {
            return Err(Error::InvalidMedia("singular box gravity filter".into()));
        }
        Ok(Self { a, b, initial })
    }

    fn pass(&self, data: &mut [[f64; 3]]) {
        let [mut z1, mut z2] = self.initial.map(|value| data[0].map(|x| value * x));
        for row in data {
            for axis in 0..3 {
                let x = row[axis];
                let y = self.b[0] * x + z1[axis];
                z1[axis] = z2[axis] + (self.b[1] * x - self.a[1] * y);
                z2[axis] = self.b[2] * x - self.a[2] * y;
                row[axis] = y;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn studio_gravity_coefficients_and_steady_state_match_binary64_bits() {
        let reference: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/studio_reference/filters.json"))
                .unwrap();
        for set in ["development", "held_out"] {
            for case in reference[set].as_array().unwrap() {
                if case["branch"] == "short" {
                    continue;
                }
                let rate = case["rate_hz"].as_f64().unwrap();
                let filter = LowPass::new(1.0 / rate).unwrap();
                for (key, actual) in [
                    ("a", &filter.a[..]),
                    ("b", &filter.b[..]),
                    ("initial_state", &filter.initial[..]),
                ] {
                    let bits: Vec<_> = actual.iter().map(|x| x.to_bits()).collect();
                    assert_eq!(serde_json::json!(bits), case[key], "{key} at {rate} Hz");
                }
            }
        }
    }
}
