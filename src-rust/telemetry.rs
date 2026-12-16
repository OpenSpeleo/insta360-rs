//! Timed sensor records embedded in INSV trailers.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::container::InsvMetadata;
use crate::{Error, Result};

const EXPOSURE_SAMPLE_SIZE: usize = 16;
const MAX_EXPOSURE_SAMPLES: usize = 10_000_000;

/// Exposure used by the camera at a media-relative timestamp.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExposureSample {
    pub timestamp: Duration,
    pub shutter_speed: Duration,
}

/// Exposure on the camera clock, before first-frame or video-time mapping.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CameraExposureSample {
    pub timestamp_micros: i64,
    pub shutter_speed: Duration,
}

/// Decodes exposure samples without discarding the measurements before video start.
///
/// Raw recordings store microseconds; legacy recordings store milliseconds.
/// Keeping this clock separate is necessary for exposure-file PTS mapping and
/// shutter-midpoint or rolling-shutter queries preceding the first video frame.
pub fn decode_camera_exposure_record(
    data: &[u8],
    metadata: &InsvMetadata,
) -> Result<Vec<CameraExposureSample>> {
    ExposureClockDecoder::new(metadata)?.decode(data, true)
}

/// Incremental exposure clock for one physical record, including pre-roll.
///
/// Studio accepts an observation only when its signed timestamp exceeds the
/// last accepted timestamp. Create a new decoder for each record. The strict
/// [`decode_camera_exposure_record`] remains available for raw validation.
pub struct ExposureClockDecoder {
    multiplier: i64,
    last_timestamp: i64,
    observed: usize,
    discarded: usize,
}

impl ExposureClockDecoder {
    /// Select the timestamp unit from the recording's gyro layout.
    pub fn new(metadata: &InsvMetadata) -> Result<Self> {
        let multiplier = match metadata.is_raw_gyro {
            Some(true) => 1,
            Some(false) => 1_000,
            None => {
                return Err(Error::InvalidMedia(
                    "metadata does not declare the exposure clock unit".into(),
                ))
            }
        };
        Ok(Self {
            multiplier,
            last_timestamp: i64::MIN,
            observed: 0,
            discarded: 0,
        })
    }

    /// Decode complete 16-byte rows. Failed chunks leave decoder state unchanged.
    pub fn decode_chunk(&mut self, data: &[u8]) -> Result<Vec<CameraExposureSample>> {
        self.decode(data, false)
    }

    /// Number of non-increasing timestamps omitted across successful chunks.
    pub fn discarded(&self) -> usize {
        self.discarded
    }

    fn decode(&mut self, data: &[u8], strict: bool) -> Result<Vec<CameraExposureSample>> {
        if !data.len().is_multiple_of(EXPOSURE_SAMPLE_SIZE) {
            return Err(Error::InvalidMedia(
                "exposure record has a truncated sample".into(),
            ));
        }
        let count = data.len() / EXPOSURE_SAMPLE_SIZE;
        if count > MAX_EXPOSURE_SAMPLES - self.observed {
            return Err(Error::InvalidMedia(
                "exposure record exceeds the sample limit".into(),
            ));
        }
        let mut samples = Vec::with_capacity(count);
        let mut last = self.last_timestamp;
        for chunk in data.as_chunks::<EXPOSURE_SAMPLE_SIZE>().0 {
            let timestamp = i64::from_le_bytes(chunk[..8].try_into().expect("timestamp width"));
            // Studio initializes the signed lower bound to INT64_MIN. A strict
            // one-shot decode preserves the first row even at this sentinel.
            if timestamp <= last {
                if !strict {
                    continue;
                }
                if !samples.is_empty() {
                    return Err(Error::InvalidMedia(
                        "exposure camera timestamps must be strictly increasing".into(),
                    ));
                }
            }
            let timestamp_micros = timestamp.checked_mul(self.multiplier).ok_or_else(|| {
                Error::InvalidMedia("exposure camera timestamp overflows microseconds".into())
            })?;
            let shutter_seconds =
                f64::from_le_bytes(chunk[8..16].try_into().expect("shutter width"));
            let shutter_speed = Duration::try_from_secs_f64(shutter_seconds).map_err(|_| {
                Error::InvalidMedia("exposure record contains an invalid shutter speed".into())
            })?;
            samples.push(CameraExposureSample {
                timestamp_micros,
                shutter_speed,
            });
            last = timestamp;
        }
        self.last_timestamp = last;
        self.observed += count;
        self.discarded += count - samples.len();
        Ok(samples)
    }
}

/// Decodes INSV exposure records (`4` and, when present, `12`).
///
/// X5 raw-gyro recordings use microsecond camera timestamps for both IMU and
/// exposure records. Legacy recordings use milliseconds. Samples captured
/// before the first video frame are omitted.
pub fn decode_exposure_record(data: &[u8], metadata: &InsvMetadata) -> Result<Vec<ExposureSample>> {
    if !metadata.supports_realtime_clock() {
        return Err(Error::MissingCapability(
            "exposure/video alignment requires a real-time recording clock".into(),
        ));
    }
    if !data.len().is_multiple_of(EXPOSURE_SAMPLE_SIZE) {
        return Err(Error::InvalidMedia(format!(
            "exposure record size {} is not divisible by {EXPOSURE_SAMPLE_SIZE}",
            data.len()
        )));
    }
    let count = data.len() / EXPOSURE_SAMPLE_SIZE;
    if count > MAX_EXPOSURE_SAMPLES {
        return Err(Error::InvalidMedia(format!(
            "exposure record contains {count} samples, exceeding the {MAX_EXPOSURE_SAMPLES} sample limit"
        )));
    }
    if count == 0 {
        return Ok(Vec::new());
    }

    let timestamp_multiplier = if metadata.is_raw_gyro == Some(true) {
        1_i128
    } else {
        1_000_i128
    };
    let first_timestamp = metadata.first_frame_timestamp.unwrap_or_else(|| {
        i64::from_le_bytes(data[..8].try_into().expect("timestamp is eight bytes"))
    });
    let first_timestamp_us = i128::from(first_timestamp) * timestamp_multiplier;
    let mut samples = Vec::with_capacity(count);

    for chunk in data.as_chunks::<EXPOSURE_SAMPLE_SIZE>().0 {
        let camera_timestamp = i64::from_le_bytes(
            chunk[..8]
                .try_into()
                .expect("exposure timestamp is eight bytes"),
        );
        let timestamp_us = i128::from(camera_timestamp) * timestamp_multiplier - first_timestamp_us;
        if timestamp_us < 0 {
            continue;
        }
        let timestamp_us = u64::try_from(timestamp_us).map_err(|_| {
            Error::InvalidMedia("media-relative exposure timestamp overflows Duration".into())
        })?;
        let shutter_seconds = f64::from_le_bytes(
            chunk[8..16]
                .try_into()
                .expect("shutter speed is eight bytes"),
        );
        if !shutter_seconds.is_finite() || shutter_seconds < 0.0 {
            return Err(Error::InvalidMedia(
                "exposure record contains an invalid shutter speed".into(),
            ));
        }
        samples.push(ExposureSample {
            timestamp: Duration::from_micros(timestamp_us),
            shutter_speed: Duration::try_from_secs_f64(shutter_seconds)
                .map_err(|_| Error::InvalidMedia("shutter speed overflows Duration".into()))?,
        });
    }
    for pair in samples.windows(2) {
        if pair[1].timestamp <= pair[0].timestamp {
            return Err(Error::InvalidMedia(
                "exposure record timestamps must be strictly increasing".into(),
            ));
        }
    }
    Ok(samples)
}
