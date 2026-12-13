//! Mapping actual video presentation times onto the camera exposure clock.

#[cfg(feature = "media")]
pub(crate) mod exposure;

use std::time::Duration;

use crate::telemetry::CameraExposureSample;
use crate::{Error, Result};

const MAX_EXACT_CAMERA_MICROS: i64 = 1_i64 << 53;

pub(crate) fn validate_camera_timestamp(timestamp_micros: i64) -> Result<()> {
    if !(-MAX_EXACT_CAMERA_MICROS..=MAX_EXACT_CAMERA_MICROS).contains(&timestamp_micros) {
        return Err(Error::InvalidMedia(
            "camera timestamp exceeds the exact microsecond range of floating-point timing".into(),
        ));
    }
    Ok(())
}

/// Frame exposure times paired with actual presentation timestamps.
///
/// The first video frame corresponds to the exposure nearest the recorded
/// first-frame camera timestamp (the later entry wins ties). Subsequent
/// exposures follow presentation order. Extra exposure records after the last
/// video frame are allowed. No nominal frame rate is used.
/// Camera timestamps and the first-frame anchor must be within ±2^53
/// microseconds, where every native integer microsecond is exactly representable.
#[derive(Clone, Debug)]
pub struct ExposureTimeline {
    presentation_micros: Vec<i64>,
    exposures: Vec<CameraExposureSample>,
}

impl ExposureTimeline {
    pub fn new(
        samples: &[CameraExposureSample],
        first_frame_timestamp_micros: i64,
        presentation_timestamps_micros: &[i64],
    ) -> Result<Self> {
        Self::with_trim(
            samples,
            first_frame_timestamp_micros,
            presentation_timestamps_micros,
            None,
        )
    }

    pub(crate) fn with_trim(
        samples: &[CameraExposureSample],
        first_frame_timestamp_micros: i64,
        presentation_timestamps_micros: &[i64],
        trim_offset: Option<usize>,
    ) -> Result<Self> {
        validate_camera_timestamp(first_frame_timestamp_micros)?;
        for sample in samples {
            validate_camera_timestamp(sample.timestamp_micros)?;
        }
        if samples.is_empty() || presentation_timestamps_micros.is_empty() {
            return Err(Error::InvalidMedia(
                "exposure mapping requires exposure samples and video timestamps".into(),
            ));
        }
        if samples
            .windows(2)
            .any(|pair| pair[0].timestamp_micros >= pair[1].timestamp_micros)
            || presentation_timestamps_micros
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
        {
            return Err(Error::InvalidMedia(
                "exposure mapping timestamps must be strictly increasing".into(),
            ));
        }
        let insertion = samples
            .partition_point(|sample| sample.timestamp_micros < first_frame_timestamp_micros);
        let nearest = if insertion == 0 {
            0
        } else if insertion == samples.len()
            || samples[insertion - 1]
                .timestamp_micros
                .abs_diff(first_frame_timestamp_micros)
                < samples[insertion]
                    .timestamp_micros
                    .abs_diff(first_frame_timestamp_micros)
        {
            insertion - 1
        } else {
            insertion
        };
        // Studio adds the segment-zero trim to the nearest exposure index,
        // preserving pre-roll. This is applied once, before any seeking.
        let anchor = nearest
            .checked_add(trim_offset.unwrap_or_default())
            .ok_or_else(|| {
                Error::InvalidMedia("trim exposure offset overflows the frame index".into())
            })?;
        let end = anchor
            .checked_add(presentation_timestamps_micros.len())
            .ok_or_else(|| Error::InvalidMedia("exposure mapping sample count overflows".into()))?;
        let exposures = samples.get(anchor..end).ok_or_else(|| {
            Error::InvalidMedia("exposure record ends before the final video frame".into())
        })?;
        Ok(Self {
            presentation_micros: presentation_timestamps_micros.to_vec(),
            exposures: exposures.to_vec(),
        })
    }

    /// Returns the camera timestamp corresponding to a video PTS, in microseconds.
    ///
    /// Between actual frame timestamps this linearly interpolates the camera
    /// clock. Queries outside the recorded video interval fail. Shutter-center,
    /// readout, and gyro timing adjustments are deliberately not applied here.
    /// Fractional microseconds are rounded to the precision of the returned
    /// absolute `f64`; exact frame timestamps preserve integer microseconds.
    pub fn timestamp_micros_at_pts(&self, pts_micros: i64) -> Result<f64> {
        self.timestamp_micros_from_origin_at_pts(pts_micros, 0)
    }

    /// Rebase before floating-point arithmetic so large camera epochs cannot
    /// erase shutter-midpoint or readout fractions on the file's shared clock.
    pub(crate) fn timestamp_micros_from_origin_at_pts(
        &self,
        pts_micros: i64,
        origin_micros: i64,
    ) -> Result<f64> {
        let left = self.preceding_frame(pts_micros)?;
        let left_pts = self.presentation_micros[left];
        let left_camera = self.exposures[left].timestamp_micros;
        let relative_camera = (i128::from(left_camera) - i128::from(origin_micros)) as f64;
        if pts_micros == left_pts {
            return Ok(relative_camera);
        }
        let right = left + 1;
        let fraction = (i128::from(pts_micros) - i128::from(left_pts)) as f64
            / (i128::from(self.presentation_micros[right]) - i128::from(left_pts)) as f64;
        let camera_delta =
            i128::from(self.exposures[right].timestamp_micros) - i128::from(left_camera);
        Ok(relative_camera + fraction * camera_delta as f64)
    }

    /// Inverts the recorded exposure clock onto the video timeline. The first
    /// presented frame is time zero. Out-of-coverage samples remain unmapped.
    #[cfg(feature = "media")]
    pub(crate) fn presentation_ns_at_camera_ns(&self, camera_ns: i128) -> Option<i128> {
        let tick = |index: usize| i128::from(self.exposures[index].timestamp_micros) * 1_000;
        let upper = self
            .exposures
            .partition_point(|sample| i128::from(sample.timestamp_micros) * 1_000 <= camera_ns);
        let left = upper.checked_sub(1)?;
        let base =
            i128::from(self.presentation_micros[left]) - i128::from(self.presentation_micros[0]);
        let delta = camera_ns - tick(left);
        if delta == 0 {
            return Some(base * 1_000);
        }
        let right_pts = *self.presentation_micros.get(upper)?;
        let span = tick(upper) - tick(left);
        let scaled = delta
            .checked_mul(i128::from(right_pts) - i128::from(self.presentation_micros[left]))?;
        let whole = scaled / span;
        let fraction_ns = ((scaled % span) * 1_000 + span / 2) / span;
        Some((base + whole) * 1_000 + fraction_ns)
    }

    /// Returns the frame's shutter duration; between frames the preceding value applies.
    pub fn shutter_speed_at_pts(&self, pts_micros: i64) -> Result<Duration> {
        Ok(self.exposures[self.preceding_frame(pts_micros)?].shutter_speed)
    }

    #[cfg(feature = "media")]
    pub(crate) fn minimum_frame_interval_micros(&self) -> Option<u64> {
        self.exposures
            .windows(2)
            .map(|pair| pair[1].timestamp_micros.abs_diff(pair[0].timestamp_micros))
            .min()
    }

    fn preceding_frame(&self, pts_micros: i64) -> Result<usize> {
        if pts_micros < self.presentation_micros[0]
            || pts_micros > self.presentation_micros[self.presentation_micros.len() - 1]
        {
            return Err(Error::InvalidMedia(
                "video timestamp is outside the exposure mapping".into(),
            ));
        }
        Ok(self
            .presentation_micros
            .partition_point(|timestamp| *timestamp <= pts_micros)
            - 1)
    }
}

#[cfg(feature = "media")]
pub(crate) fn gyro_adjustment_micros(metadata: &crate::container::InsvMetadata) -> Result<f64> {
    let value = match metadata.has_gyro_timestamp_adjust {
        Some(true) => metadata.gyro_timestamp_adjust_ms.ok_or_else(|| {
            Error::MissingCalibration("recorded gyro timestamp adjustment is missing".into())
        })?,
        Some(false) => 0.0,
        None if metadata
            .gyro_timestamp_adjust_ms
            .is_none_or(|value| value == 0.0) =>
        {
            0.0
        }
        None => {
            return Err(Error::MissingCalibration(
                "gyro timestamp adjustment lacks its validity flag".into(),
            ))
        }
    };
    let micros = value * 1_000.0;
    if !micros.is_finite() || micros.abs() > i64::MAX as f64 {
        return Err(Error::InvalidMedia(
            "gyro timestamp adjustment is outside the supported range".into(),
        ));
    }
    Ok(micros)
}
