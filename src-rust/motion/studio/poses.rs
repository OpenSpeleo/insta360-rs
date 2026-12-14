//! Pose lookup after smoothing has produced a time-ordered quaternion cache.
use super::{
    correct_box_gravity, integrate_box_gyro, projection::slerp, StudioGyro, StudioGyroSample,
};
use crate::{Error, Orientation, Result};
use std::borrow::Cow;

/// Return codes from Studio's smoothed quaternion lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum StudioPoseStatus {
    Interpolated = 0,
    Single = 2,
    Last = 3,
}

/// A time-ordered cache of orientations. Time is in seconds on the same clock
/// as the per-lens projection lookup times.
#[derive(Debug)]
pub struct StudioPoseTrack<'a>(Cow<'a, [(f64, Orientation)]>);

impl StudioPoseTrack<'static> {
    /// Process one complete, fresh gyro batch with filter 10, full
    /// output rate, no FIR and no timestamp subset. The caller must establish
    /// these settings and supply worker inputs in seconds and radians/second.
    /// This cache precedes any output heading or projector transform.
    pub fn from_box_gyro(
        samples: &[StudioGyroSample],
        gyro: StudioGyro,
        estimate_bias: bool,
    ) -> Result<Self> {
        let mut rows = integrate_box_gyro(samples, gyro, estimate_bias)?;
        let interval = (samples[samples.len() - 1].timestamp - samples[0].timestamp)
            / (samples.len() - 1) as f64;
        correct_box_gravity(&mut rows, interval)?;
        let poses = rows
            .into_iter()
            .map(|row| {
                let [x, y, z, w] = row.xyzw;
                (row.timestamp_secs, Orientation { x, y, z, w })
            })
            .collect();
        Self::checked(Cow::Owned(poses))
    }
}

impl<'a> StudioPoseTrack<'a> {
    /// Borrow and validate an already smoothed cache, preserving signs and precision.
    pub fn new(poses: &'a [(f64, Orientation)]) -> Result<Self> {
        Self::checked(Cow::Borrowed(poses))
    }

    fn checked(poses: Cow<'a, [(f64, Orientation)]>) -> Result<Self> {
        if poses.is_empty()
            || poses
                .windows(2)
                .any(|p| p[0].0 >= p[1].0 || !(p[1].0 - p[0].0).is_finite())
        {
            return Err(Error::InvalidMedia(
                "expected an increasing Studio pose timeline".into(),
            ));
        }
        for &(time, pose) in poses.iter() {
            if !time.is_finite() {
                return Err(Error::InvalidMedia(
                    "non-finite Studio pose timestamp".into(),
                ));
            }
            pose.validate()?;
        }
        Ok(Self(poses))
    }

    /// Sample between adjacent poses. Hold endpoint orientations outside the cache.
    pub fn at(&self, seconds: f64) -> Result<Orientation> {
        self.lookup(seconds).map(|(q, _)| q)
    }

    /// Return the rotation together with the worker's cache status. A time
    /// before the first pose uses interpolation at a clamped fraction of zero.
    pub fn lookup(&self, seconds: f64) -> Result<(Orientation, StudioPoseStatus)> {
        if !seconds.is_finite() {
            return Err(Error::InvalidMedia("non-finite Studio query time".into()));
        }
        let upper = self.0.partition_point(|&(time, _)| time <= seconds);
        if self.0.len() == 1 {
            return Ok((self.0[0].1, StudioPoseStatus::Single));
        }
        if upper == self.0.len() {
            return Ok((self.0[self.0.len() - 1].1, StudioPoseStatus::Last));
        }
        let index = upper.saturating_sub(1);
        let (start, a) = self.0[index];
        let (end, b) = self.0[index + 1];
        let t = ((seconds - start) / (end - start)).max(0.0);
        let q = slerp(a, b, t);
        // Eigen combines the two SIMD lanes before taking the square root.
        let norm = ((q.x * q.x + q.z * q.z) + (q.y * q.y + q.w * q.w)).sqrt();
        Ok((
            Orientation {
                w: q.w / norm,
                x: q.x / norm,
                y: q.y / norm,
                z: q.z / norm,
            },
            StudioPoseStatus::Interpolated,
        ))
    }
}
