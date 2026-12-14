//! Isolated Studio timing stages. The caller supplies resolved camera and filter metadata.
use crate::{Error, Result};

/// Batch processing paths observed for the supported filter identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum StudioFilter {
    Filter = 6,
    BoxGravity = 10,
    OfflineVqf = 21,
}

/// Dispatch decision before the filter accepts a batch of timestamped samples.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StudioBatch {
    pub filter: StudioFilter,
    /// Uses the same unit as the input timestamps and previous interval.
    pub interval: f64,
}

impl StudioBatch {
    /// Reproduce inputGyroDataBatch. The interval is an endpoint average.
    /// Short nonempty batches reuse the preceding interval and select filter 6.
    /// This stage does not establish continuity within a batch.
    pub fn resolve(
        requested: StudioFilter,
        timestamps: &[f64],
        prior_interval: f64,
    ) -> Result<Self> {
        let (filter, interval) = match timestamps {
            [] => return Err(Error::InvalidMedia("empty Studio motion batch".into())),
            [_] | [_, _] => (StudioFilter::Filter, prior_interval),
            [first, .., last] => (requested, (last - first) / (timestamps.len() - 1) as f64),
        };
        if !(interval.is_finite() && interval > 0.0) {
            return Err(Error::InvalidMedia("invalid Studio gyro interval".into()));
        }
        Ok(Self { filter, interval })
    }
}

/// Per-lens sample times from the ordinary Studio 360 readout path.
/// Does not choose source metadata or establish a camera's scan direction.
#[derive(Debug, Clone, PartialEq)]
pub struct StudioReadout {
    pub effective_delay_ms: f64,
    pub center_ms: f64,
    pub sample_seconds: [f64; 51],
}

impl StudioReadout {
    /// Convert one exposure and build the 51 lookup times before interpolation.
    /// The input delay is already resolved. Zero sweep skips this path.
    pub fn for_exposure(
        exposure_ms: f64,
        delay_ms: f64,
        shutter_seconds: f64,
        sweep_ms: f64,
        filter: StudioFilter,
    ) -> Result<Option<Self>> {
        if ![exposure_ms, delay_ms, shutter_seconds, sweep_ms]
            .into_iter()
            .all(f64::is_finite)
            || shutter_seconds < 0.0
            || sweep_ms < 0.0
        {
            return Err(Error::InvalidMedia("invalid Studio exposure timing".into()));
        }
        if sweep_ms == 0.0 {
            return Ok(None);
        }
        let delay = if filter == StudioFilter::Filter {
            delay_ms - 1.0
        } else {
            delay_ms
        };
        let effective_delay_ms = f64::from(delay as f32);
        // ARM64 StaticAddDeltaTime uses a fused operation before adding the epoch.
        let center_ms = (-0.5 * shutter_seconds).mul_add(1000.0, effective_delay_ms) + exposure_ms;
        if !center_ms.is_finite() {
            return Err(Error::InvalidMedia(
                "Studio exposure center exceeds its clock".into(),
            ));
        }
        let sweep = sweep_ms * 0.001;
        let start = sweep.mul_add(-0.5, center_ms * 0.001);
        // The unrolled constants use index * 0.02. Dividing by 50 differs
        // by one binary64 step at indices 35, 41 and 47.
        let sample_seconds = std::array::from_fn(|index| sweep.mul_add(index as f64 * 0.02, start));
        Ok(Some(Self {
            effective_delay_ms,
            center_ms,
            sample_seconds,
        }))
    }
}
