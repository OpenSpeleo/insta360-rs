//! Full-rate IMU integration between selected image exposure centers.
use super::{MotionSample, Orientation};
use crate::{Error, Result};
use serde::Serialize;
use std::time::Duration;

/// Specific-force integrals in the starting body frame, without gravity or initial velocity.
#[derive(Debug, Clone, Serialize)]
pub struct PreintegratedMotion {
    pub duration_s: f64,
    /// Maps ending body coordinates into starting body coordinates, wxyz.
    pub gyro_delta_rotation_wxyz: [f64; 4],
    pub angular_travel_rad: f64,
    pub delta_v_specific_m_s: [f64; 3],
    pub delta_p_specific_m: [f64; 3],
    pub imu_sample_count: usize,
    pub maximum_sample_gap_s: f64,
    pub acceleration_mean_start_body_g: [f64; 3],
    pub acceleration_magnitude_min_g: f64,
    pub acceleration_magnitude_max_g: f64,
    pub acceleration_departure_from_one_g_rms_g: f64,
    pub acceleration_norm_rejection_fraction: f64,
}

/// Validates ordering and finite measurements once, before any binary search.
/// Borrowing prevents mutation while frame/interval queries use the validated track.
pub struct ValidatedMotionTrack<'a> {
    samples: &'a [MotionSample],
}

impl<'a> ValidatedMotionTrack<'a> {
    pub fn new(samples: &'a [MotionSample]) -> Result<Self> {
        if samples.len() < 2
            || samples.windows(2).any(|p| p[0].timestamp >= p[1].timestamp)
            || samples.iter().any(|s| {
                !s.acceleration
                    .iter()
                    .chain(s.angular_velocity.iter())
                    .all(|v| v.is_finite())
            })
        {
            return Err(Error::InvalidMedia(
                "IMU track requires finite, strictly ordered samples".into(),
            ));
        }
        Ok(Self { samples })
    }

    /// Interpolate at the requested time without extrapolating across gaps.
    pub fn sample_at(&self, time: Duration) -> Result<MotionSample> {
        interpolate(self.samples, time)
    }

    pub fn preintegrate(&self, start: Duration, end: Duration) -> Result<PreintegratedMotion> {
        self.preintegrate_cancellable(start, end, &std::sync::atomic::AtomicBool::new(false))
    }

    pub fn preintegrate_cancellable(
        &self,
        start: Duration,
        end: Duration,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<PreintegratedMotion> {
        integrate_validated(self.samples, start, end, cancel)
    }
}

/// Caller has validated strict timestamp ordering and finite vectors.
pub(crate) fn interpolate(samples: &[MotionSample], time: Duration) -> Result<MotionSample> {
    let i = samples.partition_point(|s| s.timestamp < time);
    if let Some(s) = samples.get(i).filter(|s| s.timestamp == time) {
        return Ok(*s);
    }
    if i == 0 || i == samples.len() {
        return Err(Error::InvalidMedia(
            "IMU observation outside sample coverage".into(),
        ));
    }
    let a = samples[i - 1];
    let b = samples[i];
    let span = b.timestamp - a.timestamp;
    if span > Duration::from_millis(100) {
        return Err(Error::InvalidMedia(
            "IMU observation crosses a telemetry gap".into(),
        ));
    }
    let t = (time - a.timestamp).as_secs_f64() / span.as_secs_f64();
    Ok(MotionSample {
        timestamp: time,
        acceleration: std::array::from_fn(|i| {
            a.acceleration[i] * (1.0 - t) + b.acceleration[i] * t
        }),
        angular_velocity: std::array::from_fn(|i| {
            a.angular_velocity[i] * (1.0 - t) + b.angular_velocity[i] * t
        }),
    })
}

/// Magnitude of a linearly interpolated vector on a clipped sample interval.
/// Split at its minimum before quadrature, including a possible zero crossing.
struct LinearNorm {
    a: [f64; 3],
    b: [f64; 3],
    minimum_at: f64,
}

impl LinearNorm {
    fn new(a: [f64; 3], b: [f64; 3]) -> Self {
        // Scale before subtraction/dot products to avoid underflow for almost
        // constant vectors and overflow for large finite measurements.
        let scale = a.into_iter().chain(b).map(f64::abs).fold(0.0, f64::max);
        let minimum_at = if scale == 0.0 {
            0.0
        } else {
            let a = a.map(|v| v / scale);
            let d: [f64; 3] = std::array::from_fn(|i| b[i] / scale - a[i]);
            let squared = d.iter().map(|v| v * v).sum::<f64>();
            if squared == 0.0 {
                0.0
            } else {
                (-a.iter().zip(d).map(|(a, d)| a * d).sum::<f64>() / squared).clamp(0.0, 1.0)
            }
        };
        Self { a, b, minimum_at }
    }

    fn at(&self, t: f64) -> f64 {
        let v: [f64; 3] = std::array::from_fn(|i| self.a[i] * (1.0 - t) + self.b[i] * t);
        v[0].hypot(v[1]).hypot(v[2])
    }

    fn integral(&self, function: impl Fn(f64) -> f64) -> f64 {
        if self.a == self.b {
            return function(self.at(0.0));
        }
        let f = |t| function(self.at(t));
        [[0.0, self.minimum_at], [self.minimum_at, 1.0]]
            .into_iter()
            .filter(|[left, right]| right > left)
            .map(|[left, right]| {
                let values = [f(left), f((left + right) * 0.5), f(right)];
                let whole = (right - left) * (values[0] + 4.0 * values[1] + values[2]) / 6.0;
                if !whole.is_finite() {
                    return whole;
                }
                integrate_scalar(
                    &f,
                    [left, right],
                    values,
                    whole,
                    1e-12 * whole.abs().max(1.0),
                    16,
                )
            })
            .sum()
    }

    fn rejection_fraction(&self) -> f64 {
        let accepted = super::acceleration_norm_range(super::DEFAULT_ACCELERATION_TOLERANCE_G);
        if self.a == self.b {
            return if !accepted.contains(&self.at(0.0)) {
                1.0
            } else {
                0.0
            };
        }
        let mut rejected = 0.0;
        for [left, right] in [[0.0, self.minimum_at], [self.minimum_at, 1.0]] {
            if right > left {
                rejected += self.below(*accepted.start(), left, right)
                    + (right - left - self.below(*accepted.end(), left, right));
            }
        }
        rejected.clamp(0.0, 1.0)
    }

    // Magnitude is monotonic on either side of minimum_at. Bisection avoids
    // cancellation in quadratic roots for nearly constant/collinear vectors.
    fn below(&self, threshold: f64, left: f64, right: f64) -> f64 {
        let a = self.at(left);
        let b = self.at(right);
        if a.max(b) <= threshold {
            return right - left;
        }
        if a.min(b) >= threshold {
            return 0.0;
        }
        let mut low = left;
        let mut high = right;
        for _ in 0..48 {
            let mid = (low + high) * 0.5;
            if (self.at(mid) < threshold) == (a < threshold) {
                low = mid;
            } else {
                high = mid;
            }
        }
        let crossing = (low + high) * 0.5;
        if a < threshold {
            crossing - left
        } else {
            right - crossing
        }
    }
}

// Bounded adaptive Simpson quadrature, after splitting the norm's only cusp.
// Integrate squared departure directly instead of subtracting nearly equal
// moments around 1 g. The depth bound also keeps cancellation latency bounded.
fn integrate_scalar(
    f: &impl Fn(f64) -> f64,
    [left, right]: [f64; 2],
    [a, mid_value, b]: [f64; 3],
    whole: f64,
    tolerance: f64,
    depth: u32,
) -> f64 {
    let mid = (left + right) * 0.5;
    let low_value = f((left + mid) * 0.5);
    let high_value = f((mid + right) * 0.5);
    let low = (mid - left) * (a + 4.0 * low_value + mid_value) / 6.0;
    let high = (right - mid) * (mid_value + 4.0 * high_value + b) / 6.0;
    let error = low + high - whole;
    if depth == 0 || error.abs() <= 15.0 * tolerance {
        return (low + high + error / 15.0).max(0.0);
    }
    integrate_scalar(
        f,
        [left, mid],
        [a, low_value, mid_value],
        low,
        tolerance * 0.5,
        depth - 1,
    ) + integrate_scalar(
        f,
        [mid, right],
        [mid_value, high_value, b],
        high,
        tolerance * 0.5,
        depth - 1,
    )
}

/// Integrates all samples with interpolated endpoints. No extrapolation or assumed covariance.
/// Samples are normalized body coordinates (g, rad/s); gaps above 100 ms are rejected.
pub fn preintegrate(
    samples: &[MotionSample],
    start: Duration,
    end: Duration,
) -> Result<PreintegratedMotion> {
    preintegrate_cancellable(
        samples,
        start,
        end,
        &std::sync::atomic::AtomicBool::new(false),
    )
}
/// Cancellation-aware version of [`preintegrate`], checked at each telemetry interval.
pub fn preintegrate_cancellable(
    samples: &[MotionSample],
    start: Duration,
    end: Duration,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<PreintegratedMotion> {
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    ValidatedMotionTrack::new(samples)?.preintegrate_cancellable(start, end, cancel)
}

fn integrate_validated(
    samples: &[MotionSample],
    start: Duration,
    end: Duration,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<PreintegratedMotion> {
    let invalid = || Error::InvalidMedia("invalid or uncovered IMU integration interval".into());
    if start >= end
        || samples.len() < 2
        || start < samples[0].timestamp
        || end > samples[samples.len() - 1].timestamp
    {
        return Err(invalid());
    }
    let first = samples
        .partition_point(|s| s.timestamp <= start)
        .saturating_sub(1);
    let last = samples
        .partition_point(|s| s.timestamp < end)
        .min(samples.len() - 1);
    let mut q = Orientation::IDENTITY;
    let mut dv = [0.0; 3];
    let mut dp = [0.0; 3];
    let mut mean = [0.0; 3];
    let mut travel = 0.0;
    let mut gap: f64 = 0.0;
    let mut min: f64 = f64::INFINITY;
    let mut max: f64 = 0.0;
    let mut square = 0.0;
    let mut rejected = 0.0;
    for pair in samples[first..=last].windows(2) {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let a = pair[0];
        let b = pair[1];
        if b.timestamp <= a.timestamp {
            return Err(invalid());
        }
        let whole = (b.timestamp - a.timestamp).as_secs_f64();
        gap = gap.max(whole);
        if whole > 0.1 {
            return Err(Error::InvalidMedia(
                "IMU integration crosses a telemetry gap".into(),
            ));
        }
        let left = a.timestamp.max(start);
        let right = b.timestamp.min(end);
        if right <= left {
            continue;
        }
        let dt = (right - left).as_secs_f64();
        let clipped = |a: [f64; 3], b: [f64; 3]| {
            let at = |t: Duration| {
                let t = (t - pair[0].timestamp).as_secs_f64() / whole;
                std::array::from_fn(|i| a[i] * (1.0 - t) + b[i] * t)
            };
            LinearNorm::new(at(left), at(right))
        };
        let angular = clipped(a.angular_velocity, b.angular_velocity);
        let acceleration = clipped(a.acceleration, b.acceleration);
        travel += dt * angular.integral(|norm| norm);
        min = min.min(acceleration.at(acceleration.minimum_at));
        max = max.max(acceleration.at(0.0)).max(acceleration.at(1.0));
        square += dt * acceleration.integral(|norm| (norm - 1.0).powi(2));
        rejected += dt * acceleration.rejection_fraction();
        if ![travel, min, max, square, rejected]
            .iter()
            .all(|v| v.is_finite())
        {
            return Err(invalid());
        }
        // Subdivide long samples to bound angular and acceleration quadrature error.
        let steps = (dt / 0.001).ceil() as usize;
        let h = dt / steps as f64;
        for step in 0..steps {
            let t = ((left - a.timestamp).as_secs_f64() + (step as f64 + 0.5) * h) / whole;
            let w = std::array::from_fn::<_, 3, _>(|i| {
                a.angular_velocity[i] * (1.0 - t) + b.angular_velocity[i] * t
            });
            let f = std::array::from_fn::<_, 3, _>(|i| {
                a.acceleration[i] * (1.0 - t) + b.acceleration[i] * t
            });
            if !w.iter().chain(f.iter()).all(|v| v.is_finite()) {
                return Err(invalid());
            }
            let speed = w.iter().map(|v| v * v).sum::<f64>().sqrt();
            let half = Orientation::from_axis_angle(w, speed * h * 0.5)?;
            let force = (q * half).rotate_vector(f).map(|v| v * 9.80665);
            for i in 0..3 {
                dp[i] += dv[i] * h + 0.5 * force[i] * h * h;
                dv[i] += force[i] * h;
                mean[i] += force[i] / 9.80665 * h;
            }
            q = q * half * half;
        }
    }
    let duration_s = (end - start).as_secs_f64();
    Ok(PreintegratedMotion {
        duration_s,
        gyro_delta_rotation_wxyz: [q.w, q.x, q.y, q.z],
        angular_travel_rad: travel,
        delta_v_specific_m_s: dv,
        delta_p_specific_m: dp,
        imu_sample_count: last - first + 1,
        maximum_sample_gap_s: gap,
        acceleration_mean_start_body_g: mean.map(|v| v / duration_s),
        acceleration_magnitude_min_g: min,
        acceleration_magnitude_max_g: max,
        acceleration_departure_from_one_g_rms_g: (square / duration_s).sqrt(),
        acceleration_norm_rejection_fraction: rejected / duration_s,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_threshold_samples_qualify_inclusively() {
        for value in [0.85, 1.15] {
            assert_eq!(
                LinearNorm::new([0.0, 0.0, value], [0.0, 0.0, value]).rejection_fraction(),
                0.0
            );
        }
    }

    #[test]
    fn scalar_diagnostics_retain_reversals_extrema_and_threshold_crossings() {
        let data = [
            MotionSample {
                timestamp: Duration::ZERO,
                acceleration: [0.0, 0.0, 1.2],
                angular_velocity: [0.0, 0.0, 1.0],
            },
            MotionSample {
                timestamp: Duration::from_millis(1),
                acceleration: [0.0, 0.0, 0.8],
                angular_velocity: [0.0, 0.0, -1.0],
            },
        ];
        let full = preintegrate(&data, Duration::ZERO, data[1].timestamp).unwrap();
        assert!((full.angular_travel_rad - 0.0005).abs() < 1e-14);
        assert!((full.acceleration_magnitude_min_g - 0.8).abs() < 1e-14);
        assert!((full.acceleration_magnitude_max_g - 1.2).abs() < 1e-14);
        assert!(
            (full.acceleration_departure_from_one_g_rms_g - 0.2 / 3.0_f64.sqrt()).abs() < 1e-12
        );
        assert!((full.acceleration_norm_rejection_fraction - 0.25).abs() < 1e-12);
        // Preserve the existing midpoint vector integrals and zero net rotation.
        assert_eq!(full.gyro_delta_rotation_wxyz, [1.0, 0.0, 0.0, 0.0]);
        assert!((full.delta_v_specific_m_s[2] - 9.80665 * 0.001).abs() < 1e-14);
        assert!((full.delta_p_specific_m[2] - 9.80665 * 0.0000005).abs() < 1e-14);

        let clipped = preintegrate(
            &data,
            Duration::from_micros(125),
            Duration::from_micros(875),
        )
        .unwrap();
        assert!((clipped.angular_travel_rad - 0.00028125).abs() < 1e-14);
        assert!((clipped.acceleration_magnitude_min_g - 0.85).abs() < 1e-14);
        assert!((clipped.acceleration_magnitude_max_g - 1.15).abs() < 1e-14);
        assert!(clipped.acceleration_norm_rejection_fraction < 1e-12);
        assert!(
            (clipped.acceleration_departure_from_one_g_rms_g - 0.15 / 3.0_f64.sqrt()).abs() < 1e-12
        );

        let mid = Duration::from_micros(500);
        let a = preintegrate(&data, Duration::ZERO, mid).unwrap();
        let b = preintegrate(&data, mid, data[1].timestamp).unwrap();
        assert!(
            (a.angular_travel_rad + b.angular_travel_rad - full.angular_travel_rad).abs() < 1e-14
        );
        assert!(
            ((a.acceleration_departure_from_one_g_rms_g.powi(2)
                + b.acceleration_departure_from_one_g_rms_g.powi(2))
                * 0.5
                - full.acceleration_departure_from_one_g_rms_g.powi(2))
            .abs()
                < 1e-12
        );
        assert!(
            ((a.acceleration_norm_rejection_fraction + b.acceleration_norm_rejection_fraction)
                * 0.5
                - full.acceleration_norm_rejection_fraction)
                .abs()
                < 1e-12
        );
    }

    #[test]
    fn scalar_diagnostics_resolve_interior_norm_minimum_and_near_constant_force() {
        let data = [-1.2, 1.2].map(|x| MotionSample {
            timestamp: if x < 0.0 {
                Duration::ZERO
            } else {
                Duration::from_millis(1)
            },
            acceleration: [x, 0.6, 0.0],
            angular_velocity: [x, 0.6, 0.0],
        });
        let result = preintegrate(&data, Duration::ZERO, data[1].timestamp).unwrap();
        // Closed-form mean of sqrt(x^2 + 0.6^2), x uniform on [-1.2, 1.2].
        let mean_norm = (1.2 * 1.2_f64.hypot(0.6) + 0.36 * 2.0_f64.asinh()) / 2.4;
        assert!((result.angular_travel_rad - mean_norm * 0.001).abs() < 1e-13);
        assert!((result.acceleration_magnitude_min_g - 0.6).abs() < 1e-14);
        assert!((result.acceleration_magnitude_max_g - 1.2_f64.hypot(0.6)).abs() < 1e-14);
        assert!(
            (result.acceleration_departure_from_one_g_rms_g.powi(2)
                - (1.44 / 3.0 + 0.36 - 2.0 * mean_norm + 1.0))
                .abs()
                < 1e-11
        );
        let rejected =
            ((0.85_f64.powi(2) - 0.36).sqrt() + 1.2 - (1.15_f64.powi(2) - 0.36).sqrt()) / 1.2;
        assert!((result.acceleration_norm_rejection_fraction - rejected).abs() < 1e-12);

        let mut quiet = data;
        quiet[0].acceleration = [0.0, 0.0, 1.0 + 1e-9];
        quiet[1].acceleration = [0.0, 0.0, 1.0 - 1e-9];
        let result = preintegrate(&quiet, Duration::ZERO, quiet[1].timestamp).unwrap();
        let a = quiet[0].acceleration[2] - 1.0;
        let b = quiet[1].acceleration[2] - 1.0;
        let expected = ((a * a + a * b + b * b) / 3.0).sqrt();
        assert!((result.acceleration_departure_from_one_g_rms_g - expected).abs() < 2e-16);
        assert_eq!(result.acceleration_norm_rejection_fraction, 0.0);
    }

    #[test]
    fn validates_entire_track_before_searching_an_interval() {
        let original = samples();
        for index in [10, 900] {
            let mut bad = original.clone();
            bad[index].timestamp = bad[index - 1].timestamp;
            assert!(
                preintegrate(&bad, Duration::from_millis(400), Duration::from_millis(500)).is_err()
            );
            assert!(ValidatedMotionTrack::new(&bad).is_err());
        }
        let mut bad = original.clone();
        bad.swap(10, 11);
        assert!(ValidatedMotionTrack::new(&bad).is_err());
        bad = original;
        bad[900].acceleration[0] = f64::NAN;
        assert!(ValidatedMotionTrack::new(&bad).is_err());
    }

    #[test]
    fn interpolates_vectors_at_actual_capture_and_rejects_gaps() {
        let data: Vec<_> = [0, 20, 90, 250]
            .into_iter()
            .map(|ms| MotionSample {
                timestamp: Duration::from_millis(ms),
                acceleration: [ms as f64 / 100.0, 0.0, 1.0],
                angular_velocity: [0.0, ms as f64 / 10.0, 0.0],
            })
            .collect();
        let track = ValidatedMotionTrack::new(&data).unwrap();
        let sample = track.sample_at(Duration::from_millis(45)).unwrap();
        assert!((sample.acceleration[0] - 0.45).abs() < 1e-12);
        assert!((sample.angular_velocity[1] - 4.5).abs() < 1e-12);
        assert_eq!(
            track.sample_at(data[1].timestamp).unwrap().angular_velocity,
            data[1].angular_velocity
        );
        assert!(track.sample_at(Duration::from_millis(150)).is_err());
        assert!(track.sample_at(Duration::from_millis(251)).is_err());
        assert!(track
            .preintegrate(Duration::ZERO, Duration::from_millis(250))
            .is_err());
    }

    fn samples() -> Vec<MotionSample> {
        (0..=1000)
            .map(|i| MotionSample {
                timestamp: Duration::from_millis(i),
                acceleration: [0.0, 0.0, 1.0],
                angular_velocity: [0.0, 0.0, std::f64::consts::TAU],
            })
            .collect()
    }
    #[test]
    fn full_turn_and_stationary_specific_force_are_not_displacement() {
        let p = preintegrate(&samples(), Duration::ZERO, Duration::from_secs(1)).unwrap();
        assert!((p.angular_travel_rad - std::f64::consts::TAU).abs() < 1e-10);
        assert!((p.gyro_delta_rotation_wxyz[0].abs() - 1.0).abs() < 1e-10);
        assert!((p.delta_v_specific_m_s[2] - 9.80665).abs() < 1e-9);
        assert!((p.delta_p_specific_m[2] - 4.903325).abs() < 1e-9);
    }
    #[test]
    fn fractional_boundaries_and_subsampling() {
        let s = samples();
        let a = Duration::from_micros(250500);
        let b = Duration::from_micros(500500);
        let p = preintegrate(&s, a, b).unwrap();
        assert!((p.angular_travel_rad - std::f64::consts::FRAC_PI_2).abs() < 1e-9);
        assert!(preintegrate(&s, b, a).is_err());
        assert!(preintegrate(&s, Duration::ZERO, Duration::from_secs(2)).is_err());
        assert!(preintegrate(&[s[0], s[1000]], Duration::ZERO, Duration::from_secs(1)).is_err());
    }
    #[test]
    fn zero_rate_and_rotating_axis_composition() {
        let mut s = samples();
        for sample in &mut s {
            sample.angular_velocity = [0.0; 3];
            sample.acceleration = [1.0, 0.0, 0.0];
        }
        let stationary = preintegrate(&s, Duration::ZERO, Duration::from_secs(1)).unwrap();
        assert_eq!(stationary.gyro_delta_rotation_wxyz, [1.0, 0.0, 0.0, 0.0]);
        assert!((stationary.acceleration_mean_start_body_g[0] - 1.0).abs() < 1e-10);
        for sample in &mut s {
            let t = sample.timestamp.as_secs_f64();
            sample.angular_velocity = [1.0 - t, t, 0.3 * t];
        }
        let full = preintegrate(&s, Duration::ZERO, Duration::from_secs(1)).unwrap();
        let a = preintegrate(&s, Duration::ZERO, Duration::from_millis(500)).unwrap();
        let b = preintegrate(&s, Duration::from_millis(500), Duration::from_secs(1)).unwrap();
        let q = |p: &PreintegratedMotion| {
            let [w, x, y, z] = p.gyro_delta_rotation_wxyz;
            Orientation::new(w, x, y, z).unwrap()
        };
        let ab = q(&a) * q(&b);
        let whole = q(&full);
        assert!((ab.w - whole.w).abs() < 1e-10);
        assert!((ab.x - whole.x).abs() < 1e-10);
        let reverse = q(&b) * q(&a);
        assert!((reverse.z - whole.z).abs() > 0.01);
        let dv = q(&a).rotate_vector(b.delta_v_specific_m_s);
        let dp = q(&a).rotate_vector(b.delta_p_specific_m);
        for i in 0..3 {
            assert!(
                (a.delta_v_specific_m_s[i] + dv[i] - full.delta_v_specific_m_s[i]).abs() < 1e-8
            );
            assert!(
                (a.delta_p_specific_m[i] + a.delta_v_specific_m_s[i] * 0.5 + dp[i]
                    - full.delta_p_specific_m[i])
                    .abs()
                    < 1e-8
            );
        }
        assert!(full.acceleration_mean_start_body_g[1].abs() > 0.01);
    }
}
