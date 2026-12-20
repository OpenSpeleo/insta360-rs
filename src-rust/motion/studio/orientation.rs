//! Filter 10, full-rate output with jitter suppression and FIR disabled.
use super::{StudioGyro, StudioGyroPrefilter, StudioGyroSample};
use crate::{Error, Orientation, Result};
use std::{array::from_fn, collections::VecDeque};

type Vector = [f64; 3];
type Quaternion = [f64; 4];

/// One orientation in worker order (x, y, z, w), before smoothing.
#[derive(Clone, Copy, Debug)]
pub struct StudioOrientation {
    pub timestamp_secs: f64,
    pub xyzw: Quaternion,
    /// Sum of the rotated gravity vectors before gravity correction.
    pub cumulative_gravity: Vector,
}

/// Integrate a fresh complete batch at full rate, without FIR or timestamp
/// selection. Supply unaligned worker vectors, radians per second and seconds.
/// Choose the constructor-default bias estimator only if independently resolved.
/// No gyro padding or output extrapolation is applied.
pub fn integrate_box_gyro(
    samples: &[StudioGyroSample],
    gyro: StudioGyro,
    estimate_bias: bool,
) -> Result<Vec<StudioOrientation>> {
    if !(3..=crate::motion::MAX_MOTION_SAMPLES).contains(&samples.len())
        || !samples.windows(2).all(|s| s[0].timestamp < s[1].timestamp)
    {
        return Err(Error::InvalidMedia(
            "invalid Studio gyro count or clock".into(),
        ));
    }
    let mut result: Vec<StudioOrientation> = Vec::new();
    result
        .try_reserve_exact(samples.len() - 2)
        .map_err(|_| Error::InvalidMedia("cannot allocate Studio orientation track".into()))?;
    let mut estimator = estimate_bias.then(Bias::default);
    if let Some(state) = &mut estimator {
        for row in samples.iter().take(2000) {
            state.push(gyro.rotate(row.vectors[1]))?;
        }
    }
    let mut jitter = StudioGyroPrefilter::new(false);
    let mut previous = [0.0; 3];
    let mut time = 0.0;
    let mut q = [0.0, 0.0, 0.0, 1.0];
    let mut sum = [0.0; 3];
    for row in samples {
        let Some(row) = jitter.push(*row)? else {
            continue;
        };
        let axes = gyro.align(row.vectors[0], row.vectors[1])?;
        let mut omega = axes.angular_velocity;
        let mut timestamp_secs = row.timestamp;
        if let Some(last) = result.last() {
            if let Some(state) = &mut estimator {
                let bias = state.push(omega)?;
                omega = from_fn(|i| omega[i] - bias[i]);
            }
            let dt = row.timestamp - time;
            let delta: Vector = from_fn(|i| ((previous[i] + omega[i]) * -0.5) * dt);
            let len = norm(delta);
            let (sin, cos) = if len > 1e-5 {
                // Platform sin_cos rounding propagates through every later pose.
                libm::sincos(len * 0.5)
            } else {
                (0.5, 1.0)
            };
            let [x, y, z] = delta.map(|x| if len > 1e-5 { x * sin / len } else { x * sin });
            q = compose(normalize([x, y, z, cos]), q);
            let rotated = rotate_gravity(q, axes.gravity);
            sum = from_fn(|i| sum[i] + rotated[i]);
            timestamp_secs = (row.timestamp + time).mul_add(0.5, 0.001);
            let dot: Quaternion = from_fn(|i| last.xyzw[i] * q[i]);
            let flip = (dot[0] + dot[2]) + (dot[1] + dot[3]) < 0.0;
            if !timestamp_secs.is_finite() || !sum.iter().chain(&q).all(|x| x.is_finite()) {
                return Err(Error::InvalidMedia("Studio integration overflow".into()));
            }
            result.push(StudioOrientation {
                timestamp_secs,
                xyzw: if flip { q.map(|v| -v) } else { q },
                cumulative_gravity: sum,
            });
        } else {
            sum = axes.gravity;
            result.push(StudioOrientation {
                timestamp_secs,
                xyzw: q,
                cumulative_gravity: sum,
            });
        }
        previous = omega;
        time = row.timestamp;
    }
    Ok(result)
}

/// Apply filter 10's single gravity correction to the entire short batch.
/// Supply the mean interval of the original input in seconds. Long recordings
/// and the near-antiparallel SVD branch require separate processing.
pub fn correct_short_gravity(
    track: &mut [StudioOrientation],
    sample_interval_secs: f64,
) -> Result<()> {
    validate_track(track, sample_interval_secs)?;
    if track.len() as f64 >= super::gravity::WINDOW_SECS / sample_interval_secs + 3.0 {
        return Err(Error::MissingCapability(
            "gravity batch requires long-window correction".into(),
        ));
    }
    let mut g = track[track.len() - 1]
        .cumulative_gravity
        .map(|v| v / track.len() as f64);
    let n = norm(g);
    if !n.is_finite() || n == 0.0 {
        return Err(Error::InvalidMedia("invalid gravity direction".into()));
    }
    g = g.map(|x| x / n);
    let correction = down_alignment(g)?;
    for row in track {
        row.xyzw = compose(row.xyzw, correction);
    }
    Ok(())
}

/// Apply filter 10's full-rate gravity correction to a fresh integration track.
/// Use the mean interval of the original batch, before jitter rejection, in
/// seconds. The worker uses a single correction for short batches and a
/// per-sample correction for long batches, with a separate low-gravity path.
/// Timestamps and cumulative gravity are retained.
pub fn correct_box_gravity(
    track: &mut [StudioOrientation],
    sample_interval_secs: f64,
) -> Result<()> {
    if (track.len() as f64) < super::gravity::WINDOW_SECS / sample_interval_secs + 3.0 {
        return correct_short_gravity(track, sample_interval_secs);
    }
    validate_track(track, sample_interval_secs)?;
    let mut filtered = super::gravity::filter_cumulative(track, sample_interval_secs, |row| {
        row.cumulative_gravity
    })?;
    let low_gravity = track.iter().any(|row| norm(row.cumulative_gravity) < 0.01);
    // The worker copies the output of filtFilt into Vector3f before either
    // correction path, then promotes those entries for quaternion operations.
    for row in &mut filtered {
        *row = row.map(|v| f64::from(v as f32));
        if !row.iter().all(|v| v.is_finite()) {
            return Err(Error::InvalidMedia("non-finite filtered gravity".into()));
        }
    }
    if low_gravity {
        let correction = mean_correction(&filtered)?;
        for row in track {
            row.xyzw = compose(row.xyzw, correction);
        }
    } else {
        let mut tilt = [0.0, 0.0, 0.0, 1.0];
        for (row, g) in track.iter_mut().zip(filtered) {
            let [x, y, z] = unit(rotate(tilt, g.map(|v| -v)));
            let w = ((1.0 + z) * 0.5).sqrt();
            let delta = if w > 1e-6 {
                [y * 0.5 / w, x * (-0.5) / w, 0.0, w]
            } else {
                [1.0, 0.0, 0.0, 0.0]
            };
            tilt = compose(delta, tilt);
            let [a, b, c, d] = tilt;
            // The final ring write at 0x2ba7d78 skips normalization.
            row.xyzw = product(row.xyzw, [-a, -b, -c, d]);
        }
    }
    Ok(())
}

fn unit(v: Vector) -> Vector {
    let n = norm(v);
    if n > 0.0 {
        v.map(|a| a / n)
    } else {
        v
    }
}

fn cross([x, y, z]: Vector, [a, b, c]: Vector) -> Vector {
    [
        y.mul_add(c, -(z * b)),
        z.mul_add(a, -(x * c)),
        x.mul_add(b, -(y * a)),
    ]
}

fn rotate([x, y, z, w]: Quaternion, v: Vector) -> Vector {
    let q = [x, y, z];
    let t = cross(q, v).map(|a| a + a);
    let r = cross(q, t);
    from_fn(|i| (v[i] + t[i] * w) + r[i])
}

// A single sub-threshold cumulative norm changes the entire batch. The
// worker derives the heading from the first filtered vector and the vertical
// axis from the average of all the filtered vectors.
fn mean_correction(filtered: &[Vector]) -> Result<Quaternion> {
    let [x, y, z] = filtered[0];
    let len = (x * x + (y * y + z * z)).sqrt();
    if len == 0.0 {
        return Err(Error::InvalidMedia(
            "missing initial gravity direction".into(),
        ));
    }
    let gravity = [x / len, y / len, z / len];
    let heading = rotate(down_alignment(gravity)?, [1.0, 0.0, 0.0]);
    let total: Vector = filtered
        .iter()
        .fold([0.0; 3], |s, v| from_fn(|i| s[i] + v[i]));
    let up = unit(total.map(|v| -v / filtered.len() as f64));
    let mut lateral = cross(up, heading);
    if norm(lateral) < 1e-8 {
        lateral = cross(up, [heading[0], heading[1], heading[2] + 1e-5]);
    }
    if norm(lateral) == 0.0 {
        return Err(Error::InvalidMedia("degenerate gravity basis".into()));
    }
    let side = unit(lateral);
    let forward = cross(side, up);
    let m: [[f64; 3]; 3] = from_fn(|i| [forward[i], side[i], up[i]]);
    let trace = m[0][0] + (m[1][1] + m[2][2]);
    let mut q = [0.0; 4];
    if trace > 0.0 {
        let root = (trace + 1.0).sqrt();
        let scale = 0.5 / root;
        q[3] = 0.5 * root;
        for (i, element) in q[..3].iter_mut().enumerate() {
            let (j, k) = ((i + 1) % 3, (i + 2) % 3);
            *element = (m[k][j] - m[j][k]) * scale;
        }
    } else {
        let mut i = usize::from(m[1][1] > m[0][0]);
        if m[2][2] > m[i][i] {
            i = 2;
        }
        let (j, k) = ((i + 1) % 3, (i + 2) % 3);
        let root = (m[i][i] - m[j][j] - m[k][k] + 1.0).sqrt();
        let scale = 0.5 / root;
        q[i] = root * 0.5;
        q[3] = (m[k][j] - m[j][k]) * scale;
        q[j] = (m[j][i] + m[i][j]) * scale;
        q[k] = (m[k][i] + m[i][k]) * scale;
    }
    Ok(q)
}

fn validate_track(track: &[StudioOrientation], sample_interval_secs: f64) -> Result<()> {
    if track.is_empty()
        || track.len() > crate::motion::MAX_MOTION_SAMPLES
        || !sample_interval_secs.is_finite()
        || sample_interval_secs <= 0.0
    {
        return Err(Error::InvalidMedia("invalid gravity track".into()));
    }
    // Validate the complete batch before touching the first orientation.
    // Individual component bounds cannot catch underflow during normalization.
    let mut previous = f64::NEG_INFINITY;
    for row in track {
        if !row.timestamp_secs.is_finite()
            || row.timestamp_secs <= previous
            || !row.cumulative_gravity.iter().all(|x| x.is_finite())
        {
            return Err(Error::InvalidMedia("invalid gravity track".into()));
        }
        let [x, y, z, w] = row.xyzw;
        Orientation { x, y, z, w }.validate()?;
        previous = row.timestamp_secs;
    }
    Ok(())
}

fn down_alignment([x, y, z]: Vector) -> Result<Quaternion> {
    if -z < -0.999999999999 {
        return Err(Error::MissingCapability(
            "gravity correction requires antiparallel SVD".into(),
        ));
    }
    let length = (2.0 * (1.0 - z)).sqrt();
    let scale = length.recip();
    Ok([y * scale, (-x) * scale, 0.0, length * 0.5])
}

fn norm([x, y, z]: Vector) -> f64 {
    (z * z + (x * x + y * y)).sqrt()
}

fn normalize(q: Quaternion) -> Quaternion {
    let [x, y, z, w] = q;
    let n = ((x * x + z * z) + (y * y + w * w)).sqrt();
    q.map(|v| v / n)
}

// Preserve ARM64 fused multiply-add order in the quaternion product.
fn compose(a: Quaternion, b: Quaternion) -> Quaternion {
    normalize(product(a, b))
}

fn product([a, b, c, d]: Quaternion, [x, y, z, w]: Quaternion) -> Quaternion {
    [
        (-y).mul_add(c, z.mul_add(b, x.mul_add(d, w * a))),
        (-z).mul_add(a, x.mul_add(c, y.mul_add(d, w * b))),
        (-x).mul_add(b, y.mul_add(a, z.mul_add(d, w * c))),
        (-z).mul_add(c, (-y).mul_add(b, w.mul_add(d, -(a * x)))),
    ]
}

fn rotate_gravity([x, y, z, w]: Quaternion, [a, b, c]: Vector) -> Vector {
    let [u, v, t] = [
        (-y).mul_add(c, z * b),
        (-z).mul_add(a, x * c),
        (-x).mul_add(b, y * a),
    ]
    .map(|r| r + r);
    [
        (a + w * u) + (-y).mul_add(t, z * v),
        (b + w * v) + (-z).mul_add(u, x * t),
        (c + w * t) + (-x).mul_add(v, y * u),
    ]
}

#[derive(Default)]
struct Bias {
    sum: VecDeque<Vector>,
    variation: VecDeque<Vector>,
    value: Vector,
}
impl Bias {
    fn push(&mut self, velocity: Vector) -> Result<Vector> {
        const WIDTH: usize = 501;
        const LAG: usize = 50;
        let last = self.sum.back().copied().unwrap_or_default();
        let total: Vector = from_fn(|i| last[i] + velocity[i]);
        if !total.iter().all(|x| x.is_finite()) {
            return Err(Error::InvalidMedia("Studio gyro bias overflow".into()));
        }
        self.sum.push_back(total);
        let n = self.sum.len() - 1;
        if n >= 2 * LAG {
            let last = self.variation.back().copied().unwrap_or_default();
            let next: Vector = from_fn(|i| {
                let d = (total[i] + self.sum[n - 2 * LAG][i] - 2.0 * self.sum[n - LAG][i])
                    / (LAG + 1) as f64;
                last[i] + d * d
            });
            if !next.iter().all(|x| x.is_finite()) {
                return Err(Error::InvalidMedia("Studio gyro variation overflow".into()));
            }
            self.variation.push_back(next);
        }
        if n >= WIDTH {
            let average = |window: &mut VecDeque<Vector>| -> Vector {
                let first = window.pop_front().unwrap();
                from_fn(|i| (window.back().unwrap()[i] - first[i]) / window.len() as f64)
            };
            let mean = average(&mut self.sum);
            let change = average(&mut self.variation);
            if mean.iter().all(|v| v.abs() < 0.03) && change.iter().all(|v| v.abs() < 5e-6) {
                self.value = mean;
            }
        }
        Ok(self.value)
    }
}
