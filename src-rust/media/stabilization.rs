//! File-level camera-clock alignment and gravity-referenced stabilization.

mod metadata_runs;
mod selection;
use crate::container::PresentationTrack;
pub use selection::MotionSelection;

use std::io::{Read, Seek};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::container::{InsvInspection, InsvMetadata, VideoPtsMapType};
use crate::motion::profile::CameraMotionProfile;
use crate::motion::{
    acceleration_norm_range, decode_motion_record, AttitudeTrack, FrameMotion, FusionOptions,
    MotionSample, ReadoutDirection, ReadoutPoseTable, DEFAULT_ACCELERATION_TOLERANCE_G,
};
use crate::profile::recordings::{NativeCapture, ReadoutPolicy, RecordingFormats};
use crate::telemetry::CameraExposureSample;
use crate::timing::exposure::{unique_record, ExposureTracks};
use crate::timing::{gyro_adjustment_micros, validate_camera_timestamp, ExposureTimeline};
use crate::{Error, InsvReader, Result, RollingShutterCorrection, Stabilization, StitchConfig};

const MAX_GYRO_BYTES: u64 = 5_000_000 * 20;
const READOUT_POSES: usize = 129;
const GRAVITY_SUPPORT_WINDOW: Duration = Duration::from_millis(250);

/// Source telemetry support, independent of decoders, calibration and render resources.
/// An absent error proves the corresponding motion preparation for every chapter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MotionSupport {
    pub stabilization_error: Option<String>,
    pub rolling_shutter_error: Option<String>,
    /// Auto can omit unavailable readout, but cannot mask corrupt timing.
    pub automatic_readout_error: Option<String>,
}

/// Which requirement prevents the requested processing on this selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum MotionUnavailable {
    Algorithm,
    Telemetry,
    Readout,
    Disabled,
}

impl MotionSupport {
    /// Resolve any number of modes without reopening the recording.
    pub fn check(
        &self,
        mode: Stabilization,
        readout: RollingShutterCorrection,
    ) -> std::result::Result<(), MotionUnavailable> {
        if mode.unavailable_reason().is_some() {
            return Err(MotionUnavailable::Algorithm);
        }
        if mode == Stabilization::Off {
            return if readout == RollingShutterCorrection::Required {
                Err(MotionUnavailable::Disabled)
            } else {
                Ok(())
            };
        }
        if self.stabilization_error.is_some() {
            return Err(MotionUnavailable::Telemetry);
        }
        if match readout {
            RollingShutterCorrection::Required => self.rolling_shutter_error.is_some(),
            RollingShutterCorrection::Auto => self.automatic_readout_error.is_some(),
            RollingShutterCorrection::Off => false,
        } {
            return Err(MotionUnavailable::Readout);
        }
        Ok(())
    }

    /// Modes available for global motion. Readout has a separate qualification.
    pub fn available_modes(&self) -> impl Iterator<Item = Stabilization> + '_ {
        [
            Stabilization::Off,
            Stabilization::DirectionLock,
            Stabilization::FlowState,
            Stabilization::StudioDirectionLock,
            Stabilization::StudioFlowState,
        ]
        .into_iter()
        .filter(|&mode| self.check(mode, RollingShutterCorrection::Off).is_ok())
    }
}

impl crate::RecordingSequence {
    /// Whether a requested interval can qualify a continuous part of a damaged
    /// IMU record independently. This metadata-only check does not read the file.
    pub fn supports_scoped_motion(&self) -> bool {
        self.single_chapter_formats()
            .motion
            .is_some_and(|motion| motion.recover_damaged_runs)
    }

    pub(super) fn supports_sparse_seeks(&self) -> bool {
        self.single_chapter_formats().sparse_seeks
    }

    fn single_chapter_formats(&self) -> RecordingFormats {
        let [chapter] = self.chapters.as_slice() else {
            return RecordingFormats::default();
        };
        chapter
            .inspection
            .metadata
            .camera_profile()
            .map(|profile| profile.recording_formats())
            .unwrap_or_default()
    }
}

/// Checks timing and telemetry with bounded, adjacent-chapter motion state.
///
/// Reads sample tables and telemetry, but never decodes images or initializes GPU,
/// color or model resources. The common case prepares required readout once;
/// on failure a second pass with readout off distinguishes stabilization support
/// from a readout-only failure. Malformed timing is retained in the error fields.
/// Cancellation returns an error instead of a partial support report. Checks occur
/// between chapters; one chapter's bounded telemetry preparation is synchronous.
pub fn inspect_motion_support(
    sequence: &crate::RecordingSequence,
    cancel: &AtomicBool,
) -> Result<MotionSupport> {
    inspect_motion_support_for(sequence, cancel, MotionSelection::Recording)
}

/// Checks the requested inclusive recording-relative motion interval. A point
/// selects the next presented frame. For X4 single-chapter sources an intact
/// IMU run may qualify the range even when another section is damaged.
pub fn inspect_motion_support_in_range(
    sequence: &crate::RecordingSequence,
    cancel: &AtomicBool,
    start: Duration,
    end: Duration,
) -> Result<MotionSupport> {
    inspect_motion_support_for(sequence, cancel, MotionSelection::Inclusive { start, end })
}

/// Inspects an exact source selection. Only qualified single-chapter profiles
/// may recover an intact interval of otherwise damaged telemetry.
pub fn inspect_motion_support_for(
    sequence: &crate::RecordingSequence,
    cancel: &AtomicBool,
    selection: MotionSelection,
) -> Result<MotionSupport> {
    selection.validate(sequence)?;
    fn prepare(
        sequence: &crate::RecordingSequence,
        cancel: &AtomicBool,
        range: MotionSelection,
        rolling_shutter: RollingShutterCorrection,
    ) -> Result<()> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        if sequence.chapters.is_empty() {
            return Err(Error::InvalidMedia("recording sequence is empty".into()));
        }
        let config = StitchConfig {
            stabilization: Stabilization::DirectionLock,
            rolling_shutter,
            ..StitchConfig::default()
        };
        let mut previous = None;
        for (index, chapter) in sequence.chapters.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            let file = chapter.inputs.open_file(0)?;
            let mut reader = InsvReader::new(file)?;
            let next = FileStabilizer::from_reader_selected(
                &mut reader,
                &chapter.inspection,
                &config,
                previous.as_ref(),
                range.for_chapter(sequence, index),
                sequence.chapters.len() == 1,
            );
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            previous = next?;
        }
        Ok(())
    }
    let rolling_shutter_error = match prepare(
        sequence,
        cancel,
        selection,
        RollingShutterCorrection::Required,
    ) {
        Ok(()) => {
            return Ok(MotionSupport {
                stabilization_error: None,
                rolling_shutter_error: None,
                automatic_readout_error: None,
            })
        }
        Err(Error::Cancelled) => return Err(Error::Cancelled),
        Err(error) => Some(error.to_string()),
    };
    let stabilization_error =
        match prepare(sequence, cancel, selection, RollingShutterCorrection::Off) {
            Ok(()) => None,
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(error) => Some(error.to_string()),
        };
    let automatic_readout_error = if stabilization_error.is_some() {
        stabilization_error.clone()
    } else {
        // A later chapter can have corrupt timing even when Required stopped
        // on an earlier chapter with no readout metadata.
        match prepare(sequence, cancel, selection, RollingShutterCorrection::Auto) {
            Ok(()) => None,
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(error) => Some(error.to_string()),
        }
    };
    Ok(MotionSupport {
        automatic_readout_error,
        stabilization_error,
        rolling_shutter_error,
    })
}

#[derive(Clone)]
enum FrameClock {
    Exposure {
        timeline: ExposureTimeline,
        record: u8,
    },
    UnqualifiedCompanion,
    Decoder {
        record: u8,
        first_frame_micros: i64,
        first_pts_micros: i64,
        last_pts_micros: i64,
        exposures: Vec<CameraExposureSample>,
    },
}

impl FrameClock {
    fn record_id(&self) -> Option<u8> {
        match self {
            Self::Exposure { record, .. } | Self::Decoder { record, .. } => Some(*record),
            Self::UnqualifiedCompanion => None,
        }
    }

    fn exposure_at(&self, pts_micros: i64, origin_micros: i64) -> Result<(f64, Duration)> {
        self.exposure_if_covered(pts_micros, origin_micros)?
            .ok_or_else(|| Error::InvalidMedia("decoded frame is outside exposure coverage".into()))
    }

    fn exposure_if_covered(
        &self,
        pts_micros: i64,
        origin_micros: i64,
    ) -> Result<Option<(f64, Duration)>> {
        match self {
            Self::UnqualifiedCompanion => Err(Error::MissingCapability(
                "companion lens exposure clock is unqualified for simultaneous lens files".into(),
            )),
            Self::Exposure { timeline, .. } => Ok(Some((
                timeline.timestamp_micros_from_origin_at_pts(pts_micros, origin_micros)?,
                timeline.shutter_speed_at_pts(pts_micros)?,
            ))),
            Self::Decoder {
                first_frame_micros,
                first_pts_micros,
                last_pts_micros,
                exposures,
                ..
            } => {
                if pts_micros < *first_pts_micros || pts_micros > *last_pts_micros {
                    return Err(Error::InvalidMedia(
                        "video timestamp is outside the recorded presentation interval".into(),
                    ));
                }
                let camera_micros = pts_micros
                    .checked_sub(*first_pts_micros)
                    .and_then(|relative| first_frame_micros.checked_add(relative))
                    .ok_or_else(|| {
                        Error::InvalidMedia("decoded video time overflows the camera clock".into())
                    })?;
                validate_camera_timestamp(camera_micros)?;
                let index =
                    exposures.partition_point(|sample| sample.timestamp_micros <= camera_micros);
                if index == 0 || camera_micros > exposures[exposures.len() - 1].timestamp_micros {
                    return Ok(None);
                }
                Ok(Some((
                    (i128::from(camera_micros) - i128::from(origin_micros)) as f64,
                    exposures[index - 1].shutter_speed,
                )))
            }
        }
    }
}

/// Mapped frame centers, independent of whether IMU coverage reaches either end.
/// Retain the integer origin so chapter comparisons preserve shutter fractions.
#[derive(Clone, Copy)]
struct CaptureBounds {
    lens_count: usize,
    origin_micros: i64,
    first: [Option<f64>; 2],
    last: [Option<f64>; 2],
}

impl CaptureBounds {
    fn new(
        clocks: &[FrameClock; 2],
        presentation: &[Vec<i64>],
        origin_micros: i64,
        gyro_adjust_micros: f64,
    ) -> Result<Self> {
        let mut bounds = Self {
            lens_count: presentation.len(),
            origin_micros,
            first: [None; 2],
            last: [None; 2],
        };
        for lens in 0..bounds.lens_count {
            let capture_at = |pts| -> Result<Option<f64>> {
                Ok(clocks[lens].exposure_if_covered(pts, origin_micros)?.map(
                    |(timestamp, shutter)| {
                        timestamp + gyro_adjust_micros - shutter.as_secs_f64() * 500_000.0
                    },
                ))
            };
            bounds.first[lens] = capture_at(presentation[lens][0])?;
            bounds.last[lens] =
                capture_at(*presentation[lens].last().expect("validated video PTS"))?;
        }
        Ok(bounds)
    }

    fn require_complete(&self) -> Result<()> {
        for lens in 0..self.lens_count {
            if self.first[lens].is_none() || self.last[lens].is_none() {
                return Err(Error::InvalidMedia(
                    "decoded frame is outside exposure coverage".into(),
                ));
            }
        }
        Ok(())
    }

    fn can_continue_after(&self, previous: &Self) -> Result<bool> {
        let previous_origin = i128::from(previous.origin_micros) - i128::from(self.origin_micros);
        let mut qualified = self.lens_count == previous.lens_count;
        for lens in 0..self.lens_count.min(previous.lens_count) {
            let Some((first, last)) = self.first[lens].zip(previous.last[lens]) else {
                qualified = false;
                continue;
            };
            if first <= previous_origin as f64 + last {
                return Err(Error::InvalidMedia(format!(
                    "lens {lens} chapter capture clock repeats or moves backwards"
                )));
            }
        }
        Ok(qualified)
    }

    fn initialization_window(&self, sample_origin_micros: i64) -> Result<Duration> {
        let origin = i128::from(self.origin_micros) - i128::from(sample_origin_micros);
        let first = origin as f64
            + self.first[..self.lens_count]
                .iter()
                .copied()
                .flatten()
                .reduce(f64::min)
                .ok_or_else(|| {
                    Error::InvalidMedia("first capture is outside exposure coverage".into())
                })?;
        Duration::try_from_secs_f64((first / 1_000_000.0).min(2.0))
            .map_err(|_| Error::InvalidMedia("no gyro pre-roll precedes the first capture".into()))
    }
}

#[derive(Clone, Copy)]
struct SensorReadout {
    seconds: f64,
    direction: ReadoutDirection,
    sensor_fraction: [f64; 2],
}

impl SensorReadout {
    /// Check the complete recording before selecting a subrange. A point
    /// selection alone cannot establish the interval for either lens.
    fn resolve(
        profile: &CameraMotionProfile,
        metadata: &InsvMetadata,
        minimum_interval: Option<f64>,
        options: FusionOptions,
    ) -> Result<Self> {
        let seconds = profile.rolling_readout_seconds()?;
        if minimum_interval.is_some_and(|interval| seconds > interval + 0.000002) {
            return Err(Error::InvalidMedia(
                "sensor readout duration exceeds the recorded exposure frame interval".into(),
            ));
        }
        if seconds * (options.max_angular_speed_rad_s + options.gravity_gain)
            / (READOUT_POSES - 1) as f64
            >= std::f64::consts::FRAC_PI_2
        {
            return Err(Error::MissingCapability(
                "sensor readout cannot preserve angular winding within the bounded pose table"
                    .into(),
            ));
        }
        let (direction, sensor_fraction, _) = profile.readout_profile(metadata)?;
        Ok(Self {
            seconds,
            direction,
            sensor_fraction,
        })
    }

    fn half_micros(self) -> f64 {
        self.seconds * 500_000.0
    }
}

/// Rebase rounded interval endpoints without losing sub-microsecond coverage
/// at large camera epochs. Reject invalid offsets before the float-to-int cast.
fn coverage_endpoint(origin: i64, offset: f64) -> Result<i128> {
    let overflow = || Error::InvalidMedia("readout interval exceeds the camera clock".into());
    if !(i64::MIN as f64..-(i64::MIN as f64)).contains(&offset) {
        return Err(overflow());
    }
    let timestamp = origin.checked_add(offset as i64).ok_or_else(overflow)?;
    validate_camera_timestamp(timestamp)?;
    Ok(i128::from(timestamp))
}

pub(super) struct FileStabilizer {
    attitude: AttitudeTrack,
    // Only adjacent chapters are retained while preparing the next one. Keeping
    // original normalized samples lets us verify duplicated boundary telemetry.
    samples: Vec<MotionSample>,
    clocks: [FrameClock; 2],
    camera_origin_micros: i64,
    capture_bounds: CaptureBounds,
    gyro_adjust_micros: f64,
    mode: Stabilization,
    readout: Option<SensorReadout>,
    report: String,
    warnings: Vec<String>,
}

impl FileStabilizer {
    #[cfg(test)]
    pub(super) fn from_reader<R: Read + Seek>(
        reader: &mut InsvReader<R>,
        inspection: &InsvInspection,
        config: &StitchConfig,
    ) -> Result<Option<Self>> {
        Self::from_reader_continuing(reader, inspection, config, None)
    }

    #[cfg(test)]
    pub(super) fn from_reader_continuing<R: Read + Seek>(
        reader: &mut InsvReader<R>,
        inspection: &InsvInspection,
        config: &StitchConfig,
        previous: Option<&Self>,
    ) -> Result<Option<Self>> {
        Self::from_reader_in_range(reader, inspection, config, previous, None)
    }

    #[cfg(test)]
    pub(super) fn from_reader_in_range<R: Read + Seek>(
        reader: &mut InsvReader<R>,
        inspection: &InsvInspection,
        config: &StitchConfig,
        previous: Option<&Self>,
        range: Option<(Duration, Duration)>,
    ) -> Result<Option<Self>> {
        Self::from_reader_selected(
            reader,
            inspection,
            config,
            previous,
            range.map_or(MotionSelection::Recording, Into::into),
            true,
        )
    }

    pub(super) fn from_reader_selected<R: Read + Seek>(
        reader: &mut InsvReader<R>,
        inspection: &InsvInspection,
        config: &StitchConfig,
        previous: Option<&Self>,
        range: MotionSelection,
        single_chapter: bool,
    ) -> Result<Option<Self>> {
        config.stabilization.validate_capabilities()?;
        if config.stabilization == Stabilization::Off {
            if config.rolling_shutter == RollingShutterCorrection::Required {
                return Err(Error::InvalidMedia(
                    "required rolling-shutter correction conflicts with disabled stabilization"
                        .into(),
                ));
            }
            // A trim starting inside a chapter can fall entirely between
            // presentations. Check it on the existing reader when the native
            // tables are available. Unstabilized export also accepts files
            // outside the bounded timing parser, which the decoder resolves.
            if matches!(range, MotionSelection::Trim { start, .. } if !start.is_zero()) {
                if let Ok((tracks, _)) = reader.video_timing(false) {
                    for track in &tracks {
                        range.resolve(track)?;
                    }
                }
            }
            return Ok(None);
        }
        // Validate the camera convention before reading large telemetry payloads.
        let mut profile = CameraMotionProfile::capture_profile(&inspection.metadata)?;
        profile.qualify_imu(&inspection.metadata, true)?;
        validate_timing_metadata(&inspection.metadata)?;
        if inspection
            .records
            .iter()
            .any(|record| matches!(record.id, 6 | 128))
        {
            return Err(Error::MissingCapability(
                "stabilization of explicit timelapse frame-PTS or edited time-map records is unsupported".into(),
            ));
        }
        let gyro = unique_record(&inspection.records, 3)?.ok_or_else(|| {
            Error::MissingCapability("stabilization requires an embedded gyro record".into())
        })?;
        let presentation = qualified_frame_times(
            reader,
            inspection,
            &mut profile,
            inspection.records.iter().any(|record| record.id == 12),
            config.rolling_shutter != RollingShutterCorrection::Off,
        )?;
        // Only the renderer shares one readout across both physical files.
        // Primary-only motion observations retain their own display check.
        profile.transformed_tracks |= inspection
            .metadata
            .companion
            .as_ref()
            .is_some_and(|other| !other.identity_display);
        // Every requested interval must contain a sample even when motion
        // recovery is disabled. Heading continuity still uses full telemetry.
        let range = if single_chapter {
            range
        } else {
            if range != MotionSelection::Recording {
                for track in &presentation {
                    range.resolve(track)?;
                }
            }
            MotionSelection::Recording
        };
        let gyro_payload = reader.read_record_payload(gyro, MAX_GYRO_BYTES)?;
        let exposures =
            ExposureTracks::read(reader, &inspection.records, &inspection.metadata, true)?;
        Self::from_payloads_selected(
            profile,
            &inspection.metadata,
            config,
            &gyro_payload,
            exposures,
            presentation,
            previous,
            range,
        )
        .map(Some)
    }

    #[cfg(test)]
    fn from_payloads(
        metadata: &InsvMetadata,
        config: &StitchConfig,
        gyro_payload: &[u8],
        primary: Vec<CameraExposureSample>,
        secondary: Option<Vec<CameraExposureSample>>,
        presentation: Vec<Vec<i64>>,
    ) -> Result<Self> {
        Self::from_payloads_continuing(
            metadata,
            config,
            gyro_payload,
            primary,
            secondary,
            presentation,
            None,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn from_payloads_continuing(
        metadata: &InsvMetadata,
        config: &StitchConfig,
        gyro_payload: &[u8],
        primary: Vec<CameraExposureSample>,
        secondary: Option<Vec<CameraExposureSample>>,
        presentation: Vec<Vec<i64>>,
        previous: Option<&Self>,
    ) -> Result<Self> {
        Self::from_payloads_scoped(
            CameraMotionProfile::from_metadata(metadata)?,
            metadata,
            config,
            gyro_payload,
            ExposureTracks {
                primary,
                secondary,
                ..ExposureTracks::default()
            },
            presentation,
            previous,
            None,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn from_payloads_scoped(
        profile: CameraMotionProfile,
        metadata: &InsvMetadata,
        config: &StitchConfig,
        gyro_payload: &[u8],
        exposures: ExposureTracks,
        presentation: Vec<Vec<i64>>,
        previous: Option<&Self>,
        range: Option<(Duration, Duration)>,
    ) -> Result<Self> {
        Self::from_payloads_selected(
            profile,
            metadata,
            config,
            gyro_payload,
            exposures,
            presentation
                .into_iter()
                .map(|times| PresentationTrack::from_ticks(times, 1_000_000))
                .collect(),
            previous,
            range.map_or(MotionSelection::Recording, Into::into),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn from_payloads_selected(
        profile: CameraMotionProfile,
        metadata: &InsvMetadata,
        config: &StitchConfig,
        gyro_payload: &[u8],
        exposures: ExposureTracks,
        tracks: Vec<PresentationTrack>,
        previous: Option<&Self>,
        range: MotionSelection,
    ) -> Result<Self> {
        let mut selected = if range != MotionSelection::Recording {
            tracks
                .iter()
                .map(|track| range.resolve(track))
                .collect::<Result<Vec<_>>>()?
        } else {
            Vec::new()
        };
        let mut presentation: Vec<_> = tracks.into_iter().map(|track| track.micros).collect();
        validate_timing_metadata(metadata)?;
        if presentation.is_empty()
            || presentation.len() > 2
            || presentation
                .iter()
                .any(|track| track.is_empty() || track.windows(2).any(|pair| pair[0] >= pair[1]))
        {
            return Err(Error::InvalidMedia(
                "stabilization requires one or two unambiguous video PTS sequences".into(),
            ));
        }
        if gyro_payload.len() < 40 || !gyro_payload.len().is_multiple_of(20) {
            return Err(Error::InvalidMedia(
                "stabilization requires at least two complete raw gyro samples".into(),
            ));
        }
        let first_frame_micros = metadata.first_frame_timestamp.ok_or_else(|| {
            Error::MissingCalibration(
                "stabilization requires the first-frame camera timestamp".into(),
            )
        })?;
        validate_camera_timestamp(first_frame_micros)?;
        let exposure_mapping = match metadata.video_pts_map_type {
            Some(VideoPtsMapType::ReadingInExposureFile) => true,
            None
            | Some(VideoPtsMapType::Unknown | VideoPtsMapType::DecoderWithFirstFrameTimestamp) => {
                false
            }
            Some(VideoPtsMapType::Other(value)) => {
                return Err(Error::MissingCapability(format!(
                    "stabilization does not support video PTS mapping type {value}"
                )))
            }
        };
        let gyro_adjust_micros = gyro_adjustment_micros(metadata)?;
        let reverse_tracks = reverse_exposure_tracks(metadata, presentation.len());
        if presentation.len() == 1 {
            presentation.push(presentation[0].clone());
        }
        let shared_exposures = exposures.secondary.is_none();
        let mut warnings = Vec::new();
        for (id, count) in [4, 12].into_iter().zip(exposures.discarded) {
            if count > 0 {
                warnings.push(format!(
                    "exposure clock omitted {count} non-increasing timestamps from record {id}"
                ));
            }
        }
        // The vendor converter uses the primary exposure clock when the
        // requested lens has no secondary exposure record.
        let clocks = build_frame_clocks(
            metadata,
            exposures,
            &mut presentation,
            exposure_mapping,
            reverse_tracks,
        )?;
        let mut options = FusionOptions {
            max_angular_speed_rad_s: metadata
                .imu_range
                .unwrap()
                .gyroscope_degrees_per_second
                .to_radians()
                * 3.0_f64.sqrt(),
            ..FusionOptions::default()
        };
        let readout = if config.rolling_shutter == RollingShutterCorrection::Off {
            None
        } else {
            let interval = minimum_camera_interval(&clocks, &presentation);
            match SensorReadout::resolve(&profile, metadata, interval, options) {
                Ok(readout) => Some(readout),
                Err(error @ (Error::MissingCalibration(_) | Error::MissingCapability(_)))
                    if config.rolling_shutter == RollingShutterCorrection::Auto =>
                {
                    warnings.push(format!("rolling-shutter correction omitted: {error}"));
                    None
                }
                Err(error) => return Err(error),
            }
        };
        let half_readout = readout.map_or(0.0, SensorReadout::half_micros);
        // Build exposure clocks from the complete sample tables first so trimming the
        // requested presentation interval never moves its frame-to-exposure anchor.
        let recording_bounds = CaptureBounds::new(
            &clocks,
            &presentation,
            first_frame_micros,
            gyro_adjust_micros,
        )?;
        let mut bounded_camera_interval = None;
        if !selected.is_empty() && previous.is_none() && profile.rules.recover_damaged_runs {
            if reverse_tracks {
                selected.reverse();
            }
            let mut first = f64::INFINITY;
            let mut last = f64::NEG_INFINITY;
            for (lens, pts) in presentation.iter_mut().enumerate() {
                let selected = &pts[selected[lens.min(selected.len() - 1)].clone()];
                for &timestamp in selected {
                    let (clock, shutter) =
                        clocks[lens].exposure_at(timestamp, first_frame_micros)?;
                    let center = clock + gyro_adjust_micros - shutter.as_secs_f64() * 500_000.0;
                    first = first.min(center);
                    last = last.max(center);
                }
                *pts = selected.to_vec();
            }
            bounded_camera_interval = Some((
                coverage_endpoint(first_frame_micros, (first - half_readout).floor())?,
                coverage_endpoint(first_frame_micros, (last + half_readout).ceil())?,
            ));
        }
        let capture_bounds = if bounded_camera_interval.is_some() {
            CaptureBounds::new(
                &clocks,
                &presentation,
                first_frame_micros,
                gyro_adjust_micros,
            )?
        } else {
            recording_bounds
        };
        capture_bounds.require_complete()?;
        let selected_gyro = gyro_segment(gyro_payload, bounded_camera_interval)?;
        if selected_gyro.len() != gyro_payload.len() {
            warnings.push("gyro discontinuity outside the selected interval; heading is relative to the retained continuous motion segment".into());
        }
        let first_gyro_micros = i64::from_le_bytes(selected_gyro[..8].try_into().unwrap());
        let previous_end_micros = previous.map(Self::last_sample_camera_time).transpose()?;
        let camera_origin_micros =
            previous_end_micros.map_or(first_gyro_micros, |end| first_gyro_micros.min(end));

        let normalized_metadata = gyro_decode_metadata(metadata, camera_origin_micros);
        let mut samples = decode_motion_record(selected_gyro, &normalized_metadata)?;
        profile.normalize_samples(&mut samples)?;
        if let Some(previous) = previous {
            // File stabilizers require complete endpoints for both lenses.
            capture_bounds.can_continue_after(&previous.capture_bounds)?;
        }
        // Heading belongs to the physical run. A discarded prefix must not
        // affect initialization, and a later seek must not move the anchor.
        let extended_initialization = profile.rules.gravity_fallback;
        if previous.is_none() {
            let pre_roll = recording_bounds.initialization_window(camera_origin_micros);
            options.initialization_window = if bounded_camera_interval.is_some() {
                pre_roll.unwrap_or(options.initialization_window)
            } else {
                pre_roll?
            };
            if extended_initialization.is_some() {
                options.initialization_window = options
                    .initialization_window
                    .max(options.minimum_initialization_duration);
            }
        }
        let attitude = if let Some(previous) = previous {
            previous.continue_attitude(&mut samples, camera_origin_micros, options)?
        } else {
            AttitudeTrack::new_with_initialization_fallback(
                &samples,
                options,
                extended_initialization,
            )?
        };
        if profile.factory_calibration().is_some() {
            warnings.push("recorded IMU calibration is retained but its undocumented bias layout is not applied".into());
        }
        let diagnostics = attitude.diagnostics();
        let report = format!(
            "{:?} gravity fusion: {} IMU samples, {} gravity observations initialized from {:.3}..{:.3}s of retained telemetry, {} gravity updates, {} rejected updates; {}; {}; rolling shutter {}",
            profile.model, samples.len(), diagnostics.initialization_samples,
            diagnostics.initialization_start.as_secs_f64(), diagnostics.initialization_end.as_secs_f64(), diagnostics.gravity_updates,
            diagnostics.gravity_rejections,
            if exposure_mapping { "actual video PTS mapped through exposure timestamps" } else { "decoder PTS plus first-frame camera timestamp" },
            if shared_exposures { "primary exposure clock shared by both lenses" } else { "independent primary and secondary exposure clocks" },
            if readout.is_some() { "enabled from recorded timing and source-sensor geometry" } else { "disabled" },
        );
        let stabilizer = Self {
            attitude,
            samples,
            clocks,
            camera_origin_micros,
            capture_bounds,
            gyro_adjust_micros,
            mode: config.stabilization,
            readout,
            report,
            warnings,
        };
        // Fail during preparation if any frame/readout lies outside telemetry,
        // rather than extrapolating or discovering a missing tail after export.
        let (start, end) = stabilizer.attitude.coverage();
        for (lens, pts) in presentation.iter().enumerate() {
            for &timestamp in pts {
                let center = stabilizer.frame_center_micros(lens, timestamp)?;
                for camera_time in [center - half_readout, center + half_readout] {
                    let time = stabilizer.relative_time(camera_time)?;
                    if time < start || time > end {
                        return Err(Error::InvalidMedia(format!(
                            "lens {lens} frame at {timestamp} us exceeds gyro coverage during exposure/readout"
                        )));
                    }
                }
            }
        }
        Ok(stabilizer)
    }

    fn last_sample_camera_time(&self) -> Result<i64> {
        self.sample_camera_time(
            self.samples
                .last()
                .expect("validated nonempty gyro samples"),
        )
    }

    fn sample_camera_time(&self, sample: &MotionSample) -> Result<i64> {
        i64::try_from(sample.timestamp.as_micros())
            .ok()
            .and_then(|time| self.camera_origin_micros.checked_add(time))
            .ok_or_else(|| Error::InvalidMedia("gyro chapter timestamp overflow".into()))
    }

    fn continue_attitude(
        &self,
        samples: &mut Vec<MotionSample>,
        origin: i64,
        options: FusionOptions,
    ) -> Result<AttitudeTrack> {
        let first = origin
            .checked_add(
                i64::try_from(samples[0].timestamp.as_micros())
                    .map_err(|_| Error::InvalidMedia("gyro chapter timestamp overflow".into()))?,
            )
            .ok_or_else(|| Error::InvalidMedia("gyro chapter timestamp overflow".into()))?;
        let previous_end = self.last_sample_camera_time()?;
        let seed_time = first.min(previous_end);
        let seed_relative = seed_time
            .checked_sub(self.camera_origin_micros)
            .and_then(|value| u64::try_from(value).ok())
            .map(Duration::from_micros)
            .ok_or_else(|| {
                Error::InvalidMedia(
                    "chapter gyro clock moved backwards beyond available telemetry".into(),
                )
            })?;
        verify_overlap(&self.samples, self.camera_origin_micros, samples, origin)?;
        if first > previous_end {
            let mut bridge = *self.samples.last().expect("validated gyro samples");
            bridge.timestamp = Duration::ZERO;
            samples.insert(0, bridge);
        }
        AttitudeTrack::from_state(
            samples,
            options,
            self.attitude.pose_at(seed_relative)?,
            self.attitude.heading_at(seed_relative)?,
            self.attitude.diagnostics().residual_gyro_bias_rad_s,
        )
    }

    pub(super) fn frame_motion(&self, pts_micros: i64) -> Result<FrameMotion> {
        let centers = [
            self.frame_center_micros(0, pts_micros)?,
            self.frame_center_micros(1, pts_micros)?,
        ];
        let reference_time = self.relative_time(centers[0])?;
        let reference = self.attitude.pose_at(reference_time)?;
        let target = self.attitude.target_at(reference_time, self.mode)?;
        let mut tables = [None, None];
        for lens in 0..2 {
            if let Some(readout) = self.readout.filter(|readout| readout.seconds > 0.0) {
                let mut poses = Vec::with_capacity(READOUT_POSES);
                for index in 0..READOUT_POSES {
                    let fraction = index as f64 / (READOUT_POSES - 1) as f64;
                    let camera_time =
                        centers[lens] + (fraction - 0.5) * readout.seconds * 1_000_000.0;
                    poses.push(
                        self.attitude
                            .pose_at(self.relative_time(camera_time)?)?
                            .inverse()
                            * reference,
                    );
                }
                tables[lens] = Some(ReadoutPoseTable::new(
                    readout.direction,
                    readout.sensor_fraction,
                    poses,
                )?);
            } else if centers[lens] != centers[0] {
                // Preserve different lens exposure centers even when sensor
                // readout correction is disabled: this is a constant rotation.
                let relative = self
                    .attitude
                    .pose_at(self.relative_time(centers[lens])?)?
                    .inverse()
                    * reference;
                tables[lens] = Some(ReadoutPoseTable::new(
                    ReadoutDirection::TopToBottom,
                    [0.0, 1.0],
                    vec![relative; 2],
                )?);
            }
        }
        FrameMotion::new(target.inverse() * reference, tables)
    }

    pub(super) fn diagnostics(&self) -> String {
        self.report.clone()
    }
    pub(super) fn warnings(&self) -> &[String] {
        &self.warnings
    }

    fn frame_center_micros(&self, lens: usize, pts_micros: i64) -> Result<f64> {
        // Exposure clocks subtract the shared integer origin before any
        // fractional shutter/gyro timing is applied, preserving fine timing
        // even at the accepted absolute-camera timestamp boundaries.
        let (camera_micros, shutter) =
            self.clocks[lens].exposure_at(pts_micros, self.camera_origin_micros)?;
        Ok(camera_micros + self.gyro_adjust_micros - shutter.as_secs_f64() * 500_000.0)
    }

    fn relative_time(&self, camera_micros: f64) -> Result<Duration> {
        Duration::try_from_secs_f64(camera_micros / 1_000_000.0).map_err(|_| {
            Error::InvalidMedia(
                "frame capture time precedes the retained gyro clock or overflows".into(),
            )
        })
    }
}

fn minimum_camera_interval(clocks: &[FrameClock; 2], presentation: &[Vec<i64>]) -> Option<f64> {
    clocks
        .iter()
        .zip(presentation)
        .filter_map(|(clock, pts)| match clock {
            FrameClock::Exposure { timeline, .. } => timeline.minimum_frame_interval_micros(),
            FrameClock::UnqualifiedCompanion => None,
            FrameClock::Decoder { .. } => {
                pts.windows(2).map(|pair| pair[1].abs_diff(pair[0])).min()
            }
        })
        .min()
        .map(|micros| micros as f64 / 1_000_000.0)
}

fn qualified_frame_times<R: Read + Seek>(
    reader: &mut InsvReader<R>,
    inspection: &InsvInspection,
    profile: &mut CameraMotionProfile,
    has_secondary_exposure: bool,
    qualify_sensor_readout: bool,
) -> Result<Vec<PresentationTrack>> {
    let qualify_readout = match profile.rules.readout {
        ReadoutPolicy::Native(mode) => {
            qualify_sensor_readout
                && mode.matches_metadata(&inspection.metadata)
                && native_tracks(inspection, mode)
        }
        ReadoutPolicy::NativeDualTrack => qualify_sensor_readout && native_dual_tracks(inspection),
        ReadoutPolicy::Recorded => false,
    };
    let (presentation, identity_display) =
        reader.video_timing(qualify_sensor_readout || profile.rules.capture.is_some())?;
    profile.transformed_tracks = qualify_sensor_readout && !identity_display;
    let synchronized_dual = identity_display
        && presentation.len() == 2
        && presentation[0].same_samples(&presentation[1]);
    let native_dual_30fps = synchronized_dual && presentation[0].has_cadence(30_000, 1001);
    profile.native_readout = qualify_readout
        && match profile.rules.readout {
            ReadoutPolicy::NativeDualTrack => synchronized_dual,
            _ => native_dual_30fps,
        };
    if let Some(mode) = profile.rules.capture {
        if !(native_dual_30fps
            && has_secondary_exposure
            && !inspection.records.iter().any(|record| record.id == 15)
            && native_tracks(inspection, mode))
        {
            return Err(Error::MissingCapability(format!(
                "{:?} stabilization requires synchronized dual {}-square HEVC tracks at 30000/1001 fps, with identity track transforms, one IMU and both exposure records",
                profile.model, mode.lens_width)));
        }
    }
    Ok(presentation)
}

fn native_dual_tracks(inspection: &InsvInspection) -> bool {
    let [first, second] = inspection.video_tracks.as_slice() else {
        return false;
    };
    first.width > 0
        && first.width == first.height
        && second.width == first.width
        && second.height == first.height
        && first.codec == "hvc1"
        && second.codec == "hvc1"
}

fn native_tracks(inspection: &InsvInspection, mode: NativeCapture) -> bool {
    inspection.video_tracks.len() == 2
        && inspection.video_tracks.iter().all(|track| {
            track.width == mode.lens_width
                && track.height == mode.lens_width
                && track.codec == "hvc1"
        })
}

/// Find one contiguous sequence of physical samples covering the requested camera
/// times. Keep physical order and reject ambiguous overlap between runs. Full
/// recording preparation preserves its first structural error.
fn gyro_segment(bytes: &[u8], interval: Option<(i128, i128)>) -> Result<&[u8]> {
    let mut selected = None;
    let mut overlapping_runs = 0;
    let mut has_singleton = false;
    visit_gyro_runs(bytes, interval.is_some(), false, |run| {
        let Some((lo, hi)) = interval else {
            return Ok(());
        };
        if run.is_empty() {
            return Ok(());
        }
        let first = i128::from(raw_time(run));
        let last = i128::from(raw_time(&run[run.len() - 20..]));
        if first <= hi && last >= lo {
            if run.len() == 20 {
                has_singleton = true;
            } else {
                overlapping_runs += 1;
                if first <= lo && last >= hi {
                    selected = Some(run);
                }
            }
        }
        Ok(())
    })?;
    let Some((lo, hi)) = interval else {
        return Ok(bytes);
    };
    let selected = selected.ok_or_else(|| {
        Error::InvalidMedia(
            "no continuous gyro coverage for the selected frame exposure interval".into(),
        )
    })?;
    if overlapping_runs > 1 {
        return Err(Error::InvalidMedia(
            "multiple gyro segments overlap the selected camera timestamps".into(),
        ));
    }
    if has_singleton {
        // A lone row cannot establish a second interpolation interval. It can
        // directly contradict a physical row of the run at the same camera tick.
        // Revisit the payload only on this recovery path; do not retain an
        // allocation proportional to the number of damaged rows.
        let (rows, _) = selected.as_chunks::<20>();
        visit_gyro_runs(bytes, true, false, |run| {
            if run.len() != 20 {
                return Ok(());
            }
            let tick = raw_time(run);
            if (lo..=hi).contains(&i128::from(tick))
                && rows
                    .binary_search_by_key(&tick, |r| raw_time(r))
                    .is_ok_and(|row| rows[row].as_slice() != run)
            {
                return Err(Error::InvalidMedia(
                    "isolated gyro observation conflicts at a recorded camera timestamp".into(),
                ));
            }
            Ok(())
        })?;
    }
    Ok(selected)
}

/// Compare both sides of the intersection; an omitted intermediate sample also changes the pose.
fn verify_overlap(
    old: &[MotionSample],
    old_origin: i64,
    next: &[MotionSample],
    origin: i64,
) -> Result<()> {
    let (Some(first), Some(last)) = (next.first(), old.last()) else {
        return Ok(());
    };
    let absolute = |origin: i64, sample: &MotionSample| {
        i128::from(origin) + sample.timestamp.as_micros() as i128
    };
    let lo = absolute(origin, first);
    if lo < absolute(old_origin, &old[0]) {
        return Err(Error::InvalidMedia(
            "chapter gyro clock moved backwards".into(),
        ));
    }
    let hi =
        absolute(old_origin, last).min(absolute(origin, next.last().expect("nonempty next track")));
    if lo > hi {
        return Ok(());
    }
    let old = &old[old.partition_point(|s| absolute(old_origin, s) < lo)
        ..old.partition_point(|s| absolute(old_origin, s) <= hi)];
    let next = &next[..next.partition_point(|s| absolute(origin, s) <= hi)];
    if old.len() != next.len()
        || old.iter().zip(next).any(|(a, b)| {
            absolute(old_origin, a) != absolute(origin, b)
                || a.acceleration != b.acceleration
                || a.angular_velocity != b.angular_velocity
        })
    {
        return Err(Error::InvalidMedia(
            "conflicting overlapping IMU samples or missing observations".into(),
        ));
    }
    Ok(())
}

fn raw_time(row: &[u8]) -> i64 {
    i64::from_le_bytes(row[..8].try_into().expect("complete gyro row"))
}

/// Visits physically contiguous runs without sorting or repairing sensor observations.
fn visit_gyro_runs<'a>(
    bytes: &'a [u8],
    recover_damaged: bool,
    split_gaps: bool,
    mut finish: impl FnMut(&'a [u8]) -> Result<()>,
) -> Result<()> {
    if !bytes.len().is_multiple_of(20) {
        return Err(Error::InvalidMedia("incomplete gyro payload".into()));
    }
    let max_gap = FusionOptions::default().max_sample_gap.as_micros() as u64;
    let mut run_start = 0;
    let mut previous = None;
    for (index, sample) in bytes.chunks_exact(20).enumerate() {
        let time = raw_time(sample);
        let valid_axes = [14, 16, 18].into_iter().all(|offset| {
            let encoded = u16::from_le_bytes([sample[offset], sample[offset + 1]]);
            (9..u16::MAX - 8).contains(&encoded)
        });
        let boundary = index * 20;
        if let Err(error) = validate_camera_timestamp(time).and_then(|_| {
            if valid_axes {
                Ok(())
            } else {
                Err(Error::InvalidMedia(format!(
                    "raw gyro sample {index} reaches a sensor saturation rail"
                )))
            }
        }) {
            if !recover_damaged {
                return Err(error);
            }
            finish(&bytes[run_start..boundary])?;
            run_start = boundary + 20;
            previous = None;
            continue;
        }
        if let Some(prior) = previous {
            if time <= prior || time.abs_diff(prior) > max_gap {
                if !recover_damaged && (time <= prior || !split_gaps) {
                    return Err(Error::InvalidMedia(if time <= prior {
                        "raw gyro timestamps must be strictly increasing, including pre-roll".into()
                    } else {
                        "gyro timestamps exceed the permitted sample gap".into()
                    }));
                }
                finish(&bytes[run_start..boundary])?;
                run_start = boundary;
            }
        }
        previous = Some(time);
    }
    finish(&bytes[run_start..])
}

/// Exposure timing is available independently of normalized IMU and attitude coverage.
#[derive(Debug, Clone, Serialize)]
pub struct MetadataCaptureTiming {
    /// Physical input within the chapter's ordered InputSet.
    pub exposure_input_index: usize,
    /// Camera record containing the selected exposure (4 or 12).
    pub exposure_record_id: u8,
    /// Both physical lenses use the primary record on a qualified single-file layout.
    pub shared_primary_exposure: bool,
    pub exposure_timestamp_us: String,
    pub exposure_duration_s: f64,
    pub imu_query_time_us: String,
    pub imu_segment_id: Option<String>,
}

/// Exposure-centered unsmoothed observation for one lens on the physical camera clock.
#[derive(Debug, Clone, Serialize)]
pub struct MetadataMotionObservation {
    pub motion_segment_id: String,
    pub exposure_timestamp_us: String,
    pub exposure_duration_s: f64,
    pub imu_query_time_us: String,
    pub body_to_world_quaternion_wxyz: [f64; 4],
    pub up_body: [f64; 3],
    pub angular_velocity_body_rad_s: [f64; 3],
    pub acceleration_norm_error_g: f64,
    pub acceleration_norm_accepted: bool,
    pub gravity_window_accepted_fraction: f64,
    pub gravity_window_samples: usize,
}

/// One continuous attitude segment. Heading is independent across distinct IDs.
#[derive(Debug, Clone, Serialize)]
pub struct MetadataMotionSegment {
    pub motion_segment_id: String,
    pub start_camera_time_us: String,
    pub end_camera_time_us: String,
    pub unavailable_reason: Option<String>,
}

#[derive(Clone, Copy)]
struct GravitySupportSample {
    // Absolute camera time, retaining fractional exposure-window boundaries.
    camera_time_nanos: i128,
    accepted: bool,
}

struct SegmentTrack {
    raw_id: String,
    source: std::ops::Range<usize>,
    info: MetadataMotionSegment,
    start: Duration,
    end: Duration,
    attitude: Option<AttitudeTrack>,
    // Only the preceding window at a verified continuation point. Decisions
    // retain their original attitude; no old samples are fused again.
    gravity_history: Vec<GravitySupportSample>,
}

/// Partial metadata preparation; renderer coverage requirements remain unchanged.
pub struct ChapterMotionMetadata {
    samples: Vec<MotionSample>,
    clocks: [FrameClock; 2],
    camera_origin_micros: i64,
    gyro_adjust_micros: f64,
    capture_bounds: CaptureBounds,
    segments: Vec<SegmentTrack>,
    readout: Option<(ReadoutDirection, f64)>,
    source_coverage_complete: bool,
    source_error: Option<String>,
}
impl ChapterMotionMetadata {
    pub fn open(
        chapter: &crate::sequence::RecordingChapter,
        previous: Option<&Self>,
    ) -> Result<Self> {
        // This reads only the primary file. Its exposure clock is still useful
        // when the companion has an independent epoch and cannot be paired.
        crate::paired::DecodedLayout::physical_layout(chapter)?;
        let split_lenses = chapter.inputs.paths().len() == 2;
        let file = chapter.inputs.open_file(0)?;
        let mut reader = InsvReader::new(file)?;
        let inspection = &chapter.inspection;
        let metadata = &inspection.metadata;
        let mut profile = CameraMotionProfile::capture_profile(metadata)?;
        validate_timing_metadata(metadata)?;
        if inspection.records.iter().any(|r| matches!(r.id, 6 | 128)) {
            return Err(Error::MissingCapability(
                "edited motion timestamps are unsupported".into(),
            ));
        }
        let exposures =
            ExposureTracks::read(&mut reader, &inspection.records, metadata, !split_lenses)?;
        let mut presentation = qualified_frame_times(
            &mut reader,
            inspection,
            &mut profile,
            exposures.secondary.is_some(),
            true,
        )?
        .into_iter()
        .map(|t| t.micros)
        .collect::<Vec<_>>();
        if presentation.is_empty()
            || presentation.len() > 2
            || presentation
                .iter()
                .any(|p| p.is_empty() || p.windows(2).any(|w| w[0] >= w[1]))
        {
            return Err(Error::InvalidMedia(
                "invalid exposure/video timeline".into(),
            ));
        }
        let reverse_tracks = reverse_exposure_tracks(metadata, presentation.len());
        if presentation.len() == 1 && !split_lenses {
            // Packed A/B pictures share the same physical stream PTS.
            presentation.push(presentation[0].clone());
        }
        let exposure_mapping = match metadata.video_pts_map_type {
            Some(VideoPtsMapType::ReadingInExposureFile) => true,
            None
            | Some(VideoPtsMapType::Unknown | VideoPtsMapType::DecoderWithFirstFrameTimestamp) => {
                false
            }
            Some(VideoPtsMapType::Other(_)) => {
                return Err(Error::MissingCapability("unknown exposure mapping".into()))
            }
        };
        let clocks = build_frame_clocks(
            metadata,
            exposures,
            &mut presentation,
            exposure_mapping,
            reverse_tracks,
        )?;
        let min_interval = minimum_camera_interval(&clocks, &presentation);
        let fallback = profile.rules.gravity_fallback;
        let mut options = FusionOptions::default();
        let gyro = profile.qualify_imu(metadata, true).and_then(|range| {
            options.max_angular_speed_rad_s =
                range.gyroscope_degrees_per_second.to_radians() * 3.0_f64.sqrt();
            unique_record(&inspection.records, 3)?
                .map(|record| reader.read_record_payload(record, MAX_GYRO_BYTES))
                .transpose()
        });
        let (gyro, read_error) = match gyro {
            Ok(payload) => (payload.unwrap_or_default(), None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        let run_result = metadata_runs::unique_runs(&gyro, profile.rules.recover_damaged_runs);
        let source_error =
            read_error.or_else(|| run_result.as_ref().err().map(ToString::to_string));
        let runs = run_result.unwrap_or_default();
        let source_coverage_complete = runs.len() == 1 && runs[0].len() == gyro.len();
        let origin = runs
            .first()
            .map_or(metadata.first_frame_timestamp.unwrap_or(0), |run| {
                raw_time(run)
            });
        let normalized = gyro_decode_metadata(metadata, origin);
        let mut runs = runs.into_iter();
        let mut samples = runs
            .next()
            .map(|run| decode_motion_record(run, &normalized))
            .transpose()?
            .unwrap_or_default();
        let mut breaks = Vec::new();
        for run in runs {
            breaks.push(samples.len());
            samples.extend(decode_motion_record(run, &normalized)?);
        }
        profile.normalize_samples(&mut samples)?;
        let gyro_adjust_micros = gyro_adjustment_micros(metadata)?;
        let capture_bounds =
            CaptureBounds::new(&clocks, &presentation, origin, gyro_adjust_micros)?;
        let previous = match previous {
            Some(p) if !source_coverage_complete || !p.source_coverage_complete => {
                // A recovered run cannot seed fusion, but a proven capture overlap is still invalid.
                capture_bounds.can_continue_after(&p.capture_bounds)?;
                None
            }
            previous => previous,
        };
        let mut result = Self::from_runs(
            samples,
            clocks,
            origin,
            gyro_adjust_micros,
            options,
            capture_bounds,
            previous,
            breaks,
            fallback,
            chapter
                .group_index
                .map(u64::from)
                .unwrap_or(chapter.timeline_start.as_micros() as u64),
        )?;
        result.readout = SensorReadout::resolve(&profile, metadata, min_interval, options)
            .ok()
            .map(|readout| (readout.direction, readout.seconds));
        result.source_coverage_complete = source_coverage_complete;
        result.source_error = source_error.or_else(|| {
            result
                .samples
                .is_empty()
                .then(|| "no usable gyro observations".into())
        });
        Ok(result)
    }

    #[cfg(test)]
    fn from_samples(
        samples: Vec<MotionSample>,
        clocks: [FrameClock; 2],
        origin: i64,
        gyro_adjust_micros: f64,
        options: FusionOptions,
        capture_bounds: CaptureBounds,
        previous: Option<&Self>,
    ) -> Result<Self> {
        Self::from_runs(
            samples,
            clocks,
            origin,
            gyro_adjust_micros,
            options,
            capture_bounds,
            previous,
            Vec::new(),
            None,
            0,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn from_runs(
        mut samples: Vec<MotionSample>,
        clocks: [FrameClock; 2],
        mut origin: i64,
        gyro_adjust_micros: f64,
        options: FusionOptions,
        capture_bounds: CaptureBounds,
        previous: Option<&Self>,
        mut breaks: Vec<usize>,
        fallback: Option<Duration>,
        chapter_id: u64,
    ) -> Result<Self> {
        if !samples.is_empty() {
            crate::motion::preintegration::ValidatedMotionTrack::new(&samples)?;
        }
        let previous = match previous {
            Some(p) if capture_bounds.can_continue_after(&p.capture_bounds)? => Some(p),
            _ => None,
        };
        // A normal adjacent chapter need not duplicate telemetry. Bridge only a
        // supported sample interval, preserving heading and segment identity.
        let mut source_start = 0;
        if let Some(previous) = previous.filter(|_| !samples.is_empty()) {
            if let Some(last) = previous.samples.last() {
                let absolute =
                    i128::from(previous.camera_origin_micros) + last.timestamp.as_micros() as i128;
                let delta = i128::from(origin) - absolute;
                if delta > 0 && delta <= options.max_sample_gap.as_micros() as i128 {
                    let shift = Duration::from_micros(
                        u64::try_from(delta)
                            .map_err(|_| Error::InvalidMedia("motion clock overflow".into()))?,
                    );
                    for sample in &mut samples {
                        sample.timestamp = sample
                            .timestamp
                            .checked_add(shift)
                            .ok_or_else(|| Error::InvalidMedia("motion clock overflow".into()))?;
                    }
                    origin = i64::try_from(absolute)
                        .map_err(|_| Error::InvalidMedia("motion clock overflow".into()))?;
                    source_start = 1;
                    for index in &mut breaks {
                        *index += 1;
                    }
                    samples.insert(
                        0,
                        MotionSample {
                            timestamp: Duration::ZERO,
                            ..*last
                        },
                    );
                }
            }
        }
        // Verify overlapping evidence before using any previous attitude.
        if let Some(previous) = previous {
            verify_overlap(
                &previous.samples,
                previous.camera_origin_micros,
                &samples,
                origin,
            )?;
        }
        let mut segments = Vec::new();
        let mut start = 0;
        let mut remaining_poses = options.max_pose_count;
        let mut breaks = breaks.into_iter().peekable();
        for end in 1..=samples.len() {
            let physical_break = breaks.next_if_eq(&end).is_some();
            if end < samples.len()
                && !physical_break
                && samples[end].timestamp - samples[end - 1].timestamp <= options.max_sample_gap
            {
                continue;
            }
            if segments.len() >= metadata_runs::MAX_SEGMENTS {
                return Err(Error::InvalidMedia(
                    "too many motion segments in chapter".into(),
                ));
            }
            let options = FusionOptions {
                max_pose_count: remaining_poses,
                ..options
            };
            let part = &samples[start..end];
            let absolute = i128::from(origin) + part[0].timestamp.as_micros() as i128;
            let mut id = format!("{chapter_id}:{absolute}");
            let seed = previous.and_then(|p| {
                let relative = u64::try_from(absolute - i128::from(p.camera_origin_micros)).ok()?;
                let t = Duration::from_micros(relative);
                let segment = p.segment_at(t).ok()?;
                Some((segment, t))
            });
            let raw_id = seed.map_or_else(|| id.clone(), |(segment, _)| segment.raw_id.clone());
            let seed = seed.filter(|(segment, _)| segment.attitude.is_some());
            let attitude = if remaining_poses < 2 {
                Err(Error::InvalidMedia(
                    "chapter exceeds the fusion pose allocation limit".into(),
                ))
            } else if let Some((segment, time)) = seed {
                id = segment.info.motion_segment_id.clone();
                segment
                    .attitude
                    .as_ref()
                    .ok_or_else(|| Error::InvalidMedia("missing segment attitude".into()))
                    .and_then(|track| {
                        AttitudeTrack::from_state(
                            part,
                            options,
                            track.pose_at(time)?,
                            track.heading_at(time)?,
                            [0.0; 3],
                        )
                    })
            } else if start == 0 {
                // Only the first independent segment uses known frame pre-roll.
                // Metadata can still serve later frames when the first capture
                // has little or no IMU pre-roll; retain its default search window.
                let initialization_window = capture_bounds
                    .initialization_window(origin)
                    .unwrap_or_default()
                    .max(options.initialization_window);
                AttitudeTrack::new_with_initialization_fallback(
                    part,
                    FusionOptions {
                        initialization_window,
                        ..options
                    },
                    fallback,
                )
            } else {
                AttitudeTrack::new_with_initialization_fallback(part, options, fallback)
            };
            if let Ok(track) = &attitude {
                remaining_poses -= track.diagnostics().pose_count;
            }
            let mut gravity_history = Vec::new();
            if let (Ok(_), Some(previous), Some((segment, time))) = (&attitude, previous, seed) {
                previous.visit_gravity_support(segment, time, |sample| {
                    gravity_history.push(sample);
                })?;
            }
            let reason = attitude.as_ref().err().map(ToString::to_string);
            segments.push(SegmentTrack {
                source: start.max(source_start)..end,
                raw_id,
                info: MetadataMotionSegment {
                    motion_segment_id: id,
                    start_camera_time_us: absolute.to_string(),
                    end_camera_time_us: (i128::from(origin)
                        + part[part.len() - 1].timestamp.as_micros() as i128)
                        .to_string(),
                    unavailable_reason: reason,
                },
                start: part[0].timestamp,
                end: part[part.len() - 1].timestamp,
                attitude: attitude.ok(),
                gravity_history,
            });
            start = end;
        }
        Ok(Self {
            samples,
            clocks,
            camera_origin_micros: origin,
            gyro_adjust_micros,
            capture_bounds,
            segments,
            readout: None,
            source_coverage_complete: true,
            source_error: None,
        })
    }

    fn segment_at(&self, time: Duration) -> Result<&SegmentTrack> {
        if let Some(reason) = &self.source_error {
            return Err(Error::InvalidMedia(reason.clone()));
        }
        let i = self.segments.partition_point(|s| s.end < time);
        self.segments
            .get(i)
            .filter(|s| s.start <= time)
            .ok_or_else(|| Error::InvalidMedia("frame has no qualified motion coverage".into()))
    }

    /// Physical normalized samples by unambiguous sensor run. An adjacent-chapter
    /// integration anchor is omitted; actual repeated camera observations remain.
    pub fn source_sample_runs(&self) -> impl Iterator<Item = (&str, &[MotionSample])> {
        self.segments.iter().map(|segment| {
            (
                segment.raw_id.as_str(),
                &self.samples[segment.source.clone()],
            )
        })
    }

    /// Whether one undamaged physical run covers all original IMU rows.
    pub fn source_coverage_complete(&self) -> bool {
        self.source_coverage_complete
    }

    /// Preparation failure that prevented normalized samples, when capture timing survived.
    pub fn source_error(&self) -> Option<&str> {
        self.source_error.as_deref()
    }

    /// Readout direction and duration in seconds from the file-qualified camera profile.
    pub fn readout(&self) -> Option<(ReadoutDirection, f64)> {
        self.clocks[1].record_id().and(self.readout)
    }

    /// Readout for one physical lens whose capture clock has been qualified.
    pub fn readout_for_lens(&self, lens: usize) -> Option<(ReadoutDirection, f64)> {
        self.clocks.get(lens)?.record_id().and(self.readout)
    }

    fn exposure(&self, lens: usize, pts_micros: i64) -> Result<(f64, Duration, f64)> {
        let clock = self
            .clocks
            .get(lens)
            .ok_or_else(|| Error::InvalidMedia("invalid lens index".into()))?;
        let (exposure, shutter) = clock.exposure_at(pts_micros, self.camera_origin_micros)?;
        Ok((
            exposure,
            shutter,
            exposure + self.gyro_adjust_micros - shutter.as_secs_f64() * 500_000.0,
        ))
    }

    /// Maps a selected presentation timestamp independently of gravity initialization.
    pub fn capture_timing(&self, lens: usize, pts_micros: i64) -> Result<MetadataCaptureTiming> {
        let (exposure, shutter, center) = self.exposure(lens, pts_micros)?;
        let camera_time =
            |v: f64| (i128::from(self.camera_origin_micros) + v.round() as i128).to_string();
        let segment = Duration::try_from_secs_f64(center / 1_000_000.0)
            .ok()
            .and_then(|t| self.segment_at(t).ok());
        let record = self.clocks[lens]
            .record_id()
            .expect("qualified exposure clock");
        Ok(MetadataCaptureTiming {
            exposure_input_index: 0,
            exposure_record_id: record,
            shared_primary_exposure: self.clocks.iter().all(|c| c.record_id() == Some(4)),
            exposure_timestamp_us: camera_time(exposure),
            exposure_duration_s: shutter.as_secs_f64(),
            imu_query_time_us: camera_time(center),
            imu_segment_id: segment.map(|s| s.raw_id.clone()),
        })
    }

    /// Segment status, including intervals that could not initialize gravity.
    pub fn segments(&self) -> impl Iterator<Item = &MetadataMotionSegment> {
        self.segments.iter().map(|s| &s.info)
    }
    /// Camera-clock origin used by normalized samples; never a video timeline origin.
    pub fn camera_origin_micros(&self) -> i64 {
        self.camera_origin_micros
    }
    /// Normalized full-rate body samples (g and radians/second), relative to the camera origin.
    pub fn samples(&self) -> &[MotionSample] {
        &self.samples
    }

    fn visit_gravity_support(
        &self,
        segment: &SegmentTrack,
        time: Duration,
        mut visit: impl FnMut(GravitySupportSample),
    ) -> Result<()> {
        let origin_nanos = i128::from(self.camera_origin_micros) * 1000;
        let camera_time_nanos = origin_nanos + time.as_nanos() as i128;
        let left_nanos = camera_time_nanos - GRAVITY_SUPPORT_WINDOW.as_nanos() as i128;
        let history = &segment.gravity_history;
        let begin = history.partition_point(|s| s.camera_time_nanos < left_nanos);
        let end = history.partition_point(|s| s.camera_time_nanos <= camera_time_nanos);
        for sample in &history[begin..end] {
            visit(*sample);
        }

        let left = time
            .saturating_sub(GRAVITY_SUPPORT_WINDOW)
            .max(segment.start);
        let begin = self.samples.partition_point(|sample| {
            sample.timestamp < left
                || history.last().is_some_and(|last| {
                    origin_nanos + sample.timestamp.as_nanos() as i128 <= last.camera_time_nanos
                })
        });
        let end = self
            .samples
            .partition_point(|sample| sample.timestamp <= time);
        let attitude = segment
            .attitude
            .as_ref()
            .ok_or_else(|| Error::InvalidMedia("missing segment attitude".into()))?;
        for sample in &self.samples[begin..end] {
            let norm = sample
                .acceleration
                .iter()
                .map(|v| v * v)
                .sum::<f64>()
                .sqrt();
            let up = attitude
                .pose_at(sample.timestamp)?
                .inverse()
                .rotate_vector([0.0, 0.0, 1.0]);
            let cosine = sample
                .acceleration
                .iter()
                .zip(up)
                .map(|(a, b)| a * b)
                .sum::<f64>()
                / norm;
            visit(GravitySupportSample {
                camera_time_nanos: origin_nanos + sample.timestamp.as_nanos() as i128,
                accepted: acceleration_norm_range(DEFAULT_ACCELERATION_TOLERANCE_G).contains(&norm)
                    && cosine >= 20.0_f64.to_radians().cos(),
            });
        }
        Ok(())
    }

    /// Observes the actual selected source PTS, never the requested output FPS grid.
    pub fn observation(&self, lens: usize, pts_micros: i64) -> Result<MetadataMotionObservation> {
        let s = self;
        let (exposure, shutter, center) = s.exposure(lens, pts_micros)?;
        let time = Duration::try_from_secs_f64(center / 1_000_000.0)
            .map_err(|_| Error::InvalidMedia("frame precedes IMU coverage".into()))?;
        let segment = s.segment_at(time)?;
        let attitude = segment
            .attitude
            .as_ref()
            .ok_or_else(|| Error::InvalidMedia("missing segment attitude".into()))?;
        let q = attitude.pose_at(time)?;
        let sample = crate::motion::preintegration::interpolate(&s.samples, time)?;
        let mut accepted = 0usize;
        let mut count = 0usize;
        s.visit_gravity_support(segment, time, |sample| {
            count += 1;
            if sample.accepted {
                accepted += 1;
            }
        })?;
        let norm = sample.acceleration[0]
            .hypot(sample.acceleration[1])
            .hypot(sample.acceleration[2]);
        Ok(MetadataMotionObservation {
            motion_segment_id: segment.info.motion_segment_id.clone(),
            gravity_window_samples: count,
            gravity_window_accepted_fraction: if count > 0 {
                accepted as f64 / count as f64
            } else {
                0.0
            },
            exposure_timestamp_us: (s.camera_origin_micros as i128 + exposure.round() as i128)
                .to_string(),
            exposure_duration_s: shutter.as_secs_f64(),
            imu_query_time_us: (s.camera_origin_micros as i128 + center.round() as i128)
                .to_string(),
            body_to_world_quaternion_wxyz: [q.w, q.x, q.y, q.z],
            up_body: q.inverse().rotate_vector([0.0, 0.0, 1.0]),
            angular_velocity_body_rad_s: sample.angular_velocity,
            acceleration_norm_error_g: (norm - 1.0).abs(),
            acceleration_norm_accepted: acceleration_norm_range(DEFAULT_ACCELERATION_TOLERANCE_G)
                .contains(&norm),
        })
    }
}

// Field 80 orders two physical video tracks. Decide before expanding a
// single presentation table for packed views or a simultaneous lens pair.
fn reverse_exposure_tracks(metadata: &InsvMetadata, physical_tracks: usize) -> bool {
    physical_tracks == 2 && metadata.reverse_video_track_order == Some(true)
}

fn build_frame_clocks(
    metadata: &InsvMetadata,
    exposures: ExposureTracks,
    presentation: &mut [Vec<i64>],
    exposure_mapping: bool,
    reverse_tracks: bool,
) -> Result<[FrameClock; 2]> {
    let first_frame_micros = metadata.first_frame_timestamp.ok_or_else(|| {
        Error::MissingCalibration("first-frame camera timestamp is missing".into())
    })?;
    validate_camera_timestamp(first_frame_micros)?;
    let ExposureTracks {
        primary,
        secondary,
        trim,
        ..
    } = exposures;
    if primary.is_empty() || secondary.as_ref().is_some_and(Vec::is_empty) {
        return Err(Error::InvalidMedia(
            "stabilization exposure records are empty".into(),
        ));
    }
    let build_clock = |exposures: Vec<CameraExposureSample>, pts: &[i64], record| {
        if exposure_mapping {
            let trim_offset = if record == 4 {
                trim.primary
            } else {
                trim.secondary
            };
            ExposureTimeline::with_trim(&exposures, first_frame_micros, pts, trim_offset)
                .map(|timeline| FrameClock::Exposure { timeline, record })
        } else {
            for sample in &exposures {
                validate_camera_timestamp(sample.timestamp_micros)?;
            }
            Ok(FrameClock::Decoder {
                record,
                first_frame_micros,
                first_pts_micros: pts[0],
                last_pts_micros: *pts.last().expect("validated video PTS"),
                exposures,
            })
        }
    };
    let other_clock = match presentation.get(1) {
        Some(pts) => match secondary {
            Some(records) => build_clock(records, pts, 12)?,
            None => build_clock(primary.clone(), pts, 4)?,
        },
        None => FrameClock::UnqualifiedCompanion,
    };
    let mut clocks = [build_clock(primary, &presentation[0], 4)?, other_clock];
    if reverse_tracks {
        clocks.swap(0, 1);
        presentation.swap(0, 1);
    }
    Ok(clocks)
}

// Both callers already validated the original lens clocks. Decode raw IMU
// samples relative to the chosen camera origin, retaining pre-roll. Exposure
// mapping and the gyro adjustment apply only when querying these samples.
fn gyro_decode_metadata(metadata: &InsvMetadata, origin: i64) -> InsvMetadata {
    InsvMetadata {
        first_frame_timestamp: Some(origin),
        is_raw_gyro: metadata.is_raw_gyro,
        imu_range: metadata.imu_range,
        video_pts_map_type: Some(VideoPtsMapType::DecoderWithFirstFrameTimestamp),
        ..InsvMetadata::default()
    }
}

fn validate_timing_metadata(metadata: &InsvMetadata) -> Result<()> {
    // Tag 25 describes the sensor sweep only. SensorReadout::resolve checks
    // both lenses whenever a sweep is requested, independently of this clock.
    if let Some(tag) = metadata.malformed_clock_tag() {
        return Err(Error::InvalidMedia(format!(
            "stabilization timing metadata tag {tag} is malformed or unsupported"
        )));
    }
    if metadata.has_timelapse() {
        return Err(Error::MissingCapability(
            "stabilization of timelapse capture requires its explicit camera-time mapper".into(),
        ));
    }
    if !metadata.supports_realtime_clock() {
        return Err(Error::MissingCapability(
            "recording timing does not establish a real-time motion clock for all lenses".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::container::{CropWindow, FileRotation, ImuRange};
    use crate::motion::Orientation;
    use std::fs::File;
    use std::io::Cursor;

    const ORIGIN: i64 = 1_000_000;
    const FFT: i64 = 1_100_000;
    const YAW_COUNTS: i32 = 1_000;

    fn metadata_samples() -> Vec<MotionSample> {
        (0..=1000)
            .map(|i| MotionSample {
                timestamp: Duration::from_millis(i),
                acceleration: [0.0, 0.0, 1.0],
                angular_velocity: [0.0, 0.0, i as f64 / 1000.0],
            })
            .collect()
    }

    fn metadata_clocks(origin: i64) -> [FrameClock; 2] {
        let clock = FrameClock::Decoder {
            record: 4,
            first_frame_micros: origin,
            first_pts_micros: 0,
            last_pts_micros: 2_000_000,
            exposures: vec![
                CameraExposureSample {
                    timestamp_micros: origin,
                    shutter_speed: Duration::ZERO,
                },
                CameraExposureSample {
                    timestamp_micros: origin + 2_000_000,
                    shutter_speed: Duration::ZERO,
                },
            ],
        };
        [clock.clone(), clock]
    }

    fn metadata_sample_range(
        samples: &[MotionSample],
        start_ms: usize,
        end_ms: usize,
        previous: Option<&ChapterMotionMetadata>,
    ) -> ChapterMotionMetadata {
        let start = Duration::from_millis(start_ms as u64);
        let samples = samples[start_ms..=end_ms]
            .iter()
            .map(|sample| MotionSample {
                timestamp: sample.timestamp - start,
                ..*sample
            })
            .collect();
        ChapterMotionMetadata::from_samples(
            samples,
            metadata_clocks(ORIGIN),
            ORIGIN + start_ms as i64 * 1000,
            0.0,
            FusionOptions::default(),
            metadata_capture_bounds(ORIGIN, start_ms as i64 * 1000, end_ms as i64 * 1000),
            previous,
        )
        .unwrap()
    }

    fn metadata_capture_bounds(origin: i64, first_pts: i64, last_pts: i64) -> CaptureBounds {
        CaptureBounds::new(
            &metadata_clocks(origin),
            &[vec![first_pts, last_pts], vec![first_pts, last_pts]],
            origin,
            0.0,
        )
        .unwrap()
    }

    #[test]
    fn missing_shutter_endpoint_starts_new_motion_segment_despite_contiguous_gyro() {
        let samples = metadata_samples();
        let mut first = metadata_sample_range(&samples, 0, 300, None);
        first.capture_bounds.last[0] = None;
        let second = metadata_sample_range(&samples, 301, 700, Some(&first));
        assert_ne!(first.segments[0].raw_id, second.segments[0].raw_id);
        assert_ne!(
            first.segments[0].info.motion_segment_id,
            second.segments[0].info.motion_segment_id
        );
        assert_eq!(second.samples[0].timestamp, Duration::ZERO);
        assert_eq!(second.camera_origin_micros, ORIGIN + 301_000);
    }

    #[test]
    fn raw_capture_timing_and_source_rows_survive_failed_gravity_and_adjacent_bridge() {
        let mut samples = metadata_samples();
        for s in &mut samples {
            s.acceleration = [0.0, 0.0, 2.0];
        }
        let a = metadata_sample_range(&samples, 0, 300, None);
        let b = metadata_sample_range(&samples, 301, 600, Some(&a));
        let first = a.capture_timing(0, 300_000).unwrap();
        let next = b.capture_timing(0, 301_000).unwrap();
        assert!(a.observation(0, 300_000).is_err());
        assert!(b.observation(0, 301_000).is_err());
        assert!(first.imu_segment_id.is_some());
        assert_eq!(first.imu_segment_id, next.imu_segment_id);
        assert_eq!(next.imu_query_time_us, (ORIGIN + 301_000).to_string());
        let (_, physical) = b.source_sample_runs().next().unwrap();
        assert_eq!(physical.len(), 300);
        assert_eq!(physical[0].timestamp, Duration::from_millis(1));
    }

    #[test]
    fn pose_budget_applies_across_runs_without_losing_raw_timing() {
        let samples = metadata_samples();
        let chapter = ChapterMotionMetadata::from_runs(
            samples[..100].to_vec(),
            metadata_clocks(ORIGIN),
            ORIGIN,
            0.0,
            FusionOptions {
                max_pose_count: 50,
                ..FusionOptions::default()
            },
            metadata_capture_bounds(ORIGIN, 0, 99_000),
            None,
            vec![50],
            None,
            0,
        )
        .unwrap();
        let mut segments = chapter.segments();
        assert!(segments.next().unwrap().unavailable_reason.is_none());
        assert!(segments
            .next()
            .unwrap()
            .unavailable_reason
            .as_deref()
            .unwrap()
            .contains("limit"));
        assert!(chapter
            .capture_timing(0, 75_000)
            .unwrap()
            .imu_segment_id
            .is_some());
    }

    #[test]
    fn overlapping_records_must_contain_every_interior_observation() {
        let old = metadata_samples();
        let mut overlapping = old[100..=200].to_vec();
        overlapping.remove(50);
        assert!(verify_overlap(&old, ORIGIN, &overlapping, ORIGIN).is_err());
        assert!(verify_overlap(&old, ORIGIN, &old[100..=200], ORIGIN).is_ok());
    }

    #[test]
    fn metadata_gravity_window_survives_short_chapters_and_overlap() {
        let mut samples = metadata_samples();
        for (i, sample) in samples.iter_mut().enumerate() {
            sample.angular_velocity = [0.0; 3];
            if i > 250 && (i / 10) % 2 == 1 {
                sample.acceleration[2] = 1.2;
            }
        }
        let whole = metadata_sample_range(&samples, 0, 1000, None);
        let mut previous = metadata_sample_range(&samples, 0, 300, None);
        for start_ms in (301..601).step_by(10) {
            let next = metadata_sample_range(&samples, start_ms, start_ms + 9, Some(&previous));
            for offset_us in [0, 500, 9000] {
                let pts = start_ms as i64 * 1000 + offset_us;
                let actual = next.observation(0, pts).unwrap();
                let expected = whole.observation(0, pts).unwrap();
                assert_eq!(actual.motion_segment_id, expected.motion_segment_id);
                assert_eq!(
                    actual.gravity_window_samples,
                    expected.gravity_window_samples
                );
                assert_eq!(
                    actual.gravity_window_accepted_fraction,
                    expected.gravity_window_accepted_fraction
                );
                assert_eq!(
                    actual.gravity_window_samples,
                    if offset_us == 500 { 250 } else { 251 }
                );
                // With constant up and zero rotation, the magnitude gate alone
                // gives an independent expectation for accepted measurements.
                let accepted = samples
                    .iter()
                    .filter(|sample| {
                        let micros = sample.timestamp.as_micros() as i64;
                        (pts - 250_000..=pts).contains(&micros) && sample.acceleration[2] == 1.0
                    })
                    .count();
                assert_eq!(
                    actual.gravity_window_accepted_fraction,
                    accepted as f64 / actual.gravity_window_samples as f64
                );
            }
            assert_eq!(
                next.samples().len(),
                11,
                "history must not extend public samples"
            );
            assert!(next.segments[0].gravity_history.len() <= 251);
            previous = next;
        }

        // Start well before the previous chapter's tail: retaining only that
        // tail would omit the preceding window at this continuation point.
        let mut overlap_previous = metadata_sample_range(&samples, 0, 1000, None);
        // Only the sensor tail overlaps: the preceding chapter's images end
        // before the next chapter's first capture at 300 ms.
        overlap_previous.capture_bounds = metadata_capture_bounds(ORIGIN, 0, 299_000);
        let overlap = metadata_sample_range(&samples, 300, 700, Some(&overlap_previous));
        for pts in [300_000, 300_500, 400_000, 700_000] {
            let actual = overlap.observation(0, pts).unwrap();
            let expected = whole.observation(0, pts).unwrap();
            assert_eq!(
                actual.gravity_window_samples,
                expected.gravity_window_samples
            );
            assert_eq!(
                actual.gravity_window_accepted_fraction,
                expected.gravity_window_accepted_fraction
            );
        }
    }

    #[test]
    fn metadata_gravity_history_resets_after_gap_or_failed_segment() {
        let samples = metadata_samples();
        let previous = metadata_sample_range(&samples, 0, 300, None);
        let after_gap = metadata_sample_range(&samples, 501, 800, Some(&previous));
        let fresh = after_gap.observation(0, 502_000).unwrap();
        assert_eq!(fresh.gravity_window_samples, 2);
        assert_ne!(
            fresh.motion_segment_id,
            previous.observation(0, 300_000).unwrap().motion_segment_id
        );
        assert!(after_gap.segments[0].gravity_history.is_empty());

        // The short segment after the gap cannot initialize attitude. Even an
        // adjacent subsequent chapter must start its own support history.
        let failed = metadata_sample_range(&samples, 501, 510, Some(&previous));
        assert!(failed.segments[0].attitude.is_none());
        let restarted = metadata_sample_range(&samples, 511, 800, Some(&failed));
        let fresh = restarted.observation(0, 511_000).unwrap();
        assert_eq!(fresh.gravity_window_samples, 2);
        assert!(restarted.segments[0].gravity_history.is_empty());

        // Nor may a later gap inside a chapter reuse that chapter's carried
        // history from its first, successfully continued segment.
        let mut with_gap = samples[301..=800].to_vec();
        with_gap.retain(|sample| {
            sample.timestamp <= Duration::from_millis(350)
                || sample.timestamp >= Duration::from_millis(501)
        });
        for sample in &mut with_gap {
            sample.timestamp -= Duration::from_millis(301);
        }
        let separated = ChapterMotionMetadata::from_samples(
            with_gap,
            metadata_clocks(ORIGIN),
            ORIGIN + 301_000,
            0.0,
            FusionOptions::default(),
            metadata_capture_bounds(ORIGIN, 301_000, 800_000),
            Some(&previous),
        )
        .unwrap();
        assert!(!separated.segments[0].gravity_history.is_empty());
        assert!(separated.segments[1].gravity_history.is_empty());
        assert_eq!(
            separated
                .observation(0, 502_000)
                .unwrap()
                .gravity_window_samples,
            2
        );
    }

    #[test]
    fn metadata_keeps_good_frames_around_gap_and_interpolates_capture() {
        let mut samples = metadata_samples();
        samples.retain(|s| {
            s.timestamp <= Duration::from_millis(300) || s.timestamp >= Duration::from_millis(600)
        });
        assert!(
            AttitudeTrack::new(&samples, FusionOptions::default()).is_err(),
            "renderer must remain strict"
        );
        let motion = ChapterMotionMetadata::from_samples(
            samples,
            metadata_clocks(ORIGIN),
            ORIGIN,
            0.0,
            FusionOptions::default(),
            metadata_capture_bounds(ORIGIN, 100_500, 1_100_000),
            None,
        )
        .unwrap();
        let early = motion.observation(0, 100_500).unwrap();
        let late = motion.observation(0, 800_000).unwrap();
        assert!((early.angular_velocity_body_rad_s[2] - 0.1005).abs() < 1e-12);
        assert_ne!(early.motion_segment_id, late.motion_segment_id);
        assert_eq!(motion.segments().count(), 2);
        assert!(motion.observation(0, 450_000).is_err());
        assert!(
            motion.observation(0, 1_100_000).is_err(),
            "uncovered tail is frame-local"
        );
    }

    #[test]
    fn metadata_local_initialization_failure_does_not_discard_later_segment() {
        let mut samples = metadata_samples();
        samples.retain(|s| {
            s.timestamp < Duration::from_millis(10) || s.timestamp >= Duration::from_millis(600)
        });
        let motion = ChapterMotionMetadata::from_samples(
            samples,
            metadata_clocks(ORIGIN),
            ORIGIN,
            0.0,
            FusionOptions::default(),
            metadata_capture_bounds(ORIGIN, 5_000, 800_000),
            None,
        )
        .unwrap();
        assert!(motion
            .segments()
            .next()
            .unwrap()
            .unavailable_reason
            .is_some());
        assert!(motion.observation(0, 5_000).is_err());
        assert!(motion.observation(0, 800_000).is_ok());
    }

    #[test]
    fn metadata_continues_overlap_and_adjacent_chapters_but_not_gaps() {
        let samples = metadata_samples();
        let previous = ChapterMotionMetadata::from_samples(
            samples.clone(),
            metadata_clocks(ORIGIN),
            ORIGIN,
            0.0,
            FusionOptions::default(),
            metadata_capture_bounds(ORIGIN, 0, 799_000),
            None,
        )
        .unwrap();
        let prior = previous.observation(0, 799_000).unwrap();
        for offset_ms in [800, 1001, 1200] {
            let origin = ORIGIN + offset_ms * 1000;
            let mut next = samples.clone();
            for sample in &mut next {
                sample.angular_velocity[2] += offset_ms as f64 / 1000.0;
            }
            // Copy overlap byte-for-byte, as encoded normalized records do.
            for (i, sample) in next.iter_mut().enumerate() {
                if let Some(old) = samples.get(i + offset_ms as usize) {
                    sample.angular_velocity = old.angular_velocity;
                }
            }
            let motion = ChapterMotionMetadata::from_samples(
                next,
                metadata_clocks(origin),
                origin,
                0.0,
                FusionOptions::default(),
                metadata_capture_bounds(origin, 0, 1_000_000),
                Some(&previous),
            )
            .unwrap();
            assert_eq!(motion.capture_bounds.origin_micros, origin);
            assert_eq!(motion.capture_bounds.first, [Some(0.0); 2]);
            if offset_ms == 1001 {
                assert_eq!(motion.camera_origin_micros, ORIGIN + 1_000_000);
                assert_eq!(motion.samples()[0].timestamp, Duration::ZERO);
            }
            let observation = motion.observation(0, 100_000).unwrap();
            assert_eq!(
                observation.imu_query_time_us,
                (origin + 100_000).to_string()
            );
            assert_eq!(
                observation.motion_segment_id == prior.motion_segment_id,
                offset_ms != 1200
            );
            if offset_ms == 800 {
                let expected = previous.observation(0, 900_000).unwrap();
                for (a, b) in observation
                    .body_to_world_quaternion_wxyz
                    .iter()
                    .zip(expected.body_to_world_quaternion_wxyz)
                {
                    assert!((a - b).abs() < 1e-9);
                }
            }
        }
        let mut conflict = samples.clone();
        conflict[0].acceleration[0] = 0.1;
        assert!(ChapterMotionMetadata::from_samples(
            conflict,
            metadata_clocks(ORIGIN),
            ORIGIN,
            0.0,
            FusionOptions::default(),
            metadata_capture_bounds(ORIGIN, 800_000, 1_000_000),
            Some(&previous)
        )
        .is_err());
    }

    #[test]
    fn metadata_capture_clocks_advance_for_both_mapped_lenses() {
        for origin in [ORIGIN, (1_i64 << 53) - 2_000_000] {
            for exposure_mapping in [false, true] {
                for reverse in [false, true] {
                    let prepare = |delay: i64,
                                   single: bool,
                                   previous: Option<&ChapterMotionMetadata>|
                     -> Result<ChapterMotionMetadata> {
                        let mut metadata = metadata();
                        metadata.first_frame_timestamp = Some(origin + 100_000 + delay);
                        metadata.reverse_video_track_order = Some(reverse);
                        let exposure = |offset, shutter| CameraExposureSample {
                            timestamp_micros: origin + offset + delay,
                            shutter_speed: Duration::from_micros(shutter),
                        };
                        let mut presentation = if single {
                            vec![vec![7_000], vec![9_000]]
                        } else {
                            vec![vec![10_000, 60_000], vec![10_000, 70_000, 150_000]]
                        };
                        let clocks = build_frame_clocks(
                            &metadata,
                            ExposureTracks {
                                primary: vec![exposure(100_000, 10_001), exposure(150_000, 10_001)],
                                secondary: Some(vec![
                                    exposure(100_000, 20_001),
                                    exposure(160_000, 20_001),
                                    exposure(240_000, 20_001),
                                ]),
                                ..ExposureTracks::default()
                            },
                            &mut presentation,
                            exposure_mapping,
                            reverse,
                        )?;
                        let bounds = CaptureBounds::new(&clocks, &presentation, origin, 2_000.0)?;
                        if !single {
                            assert_eq!(
                                bounds.last,
                                if reverse {
                                    [Some(231_999.5), Some(146_999.5)]
                                } else {
                                    [Some(146_999.5), Some(231_999.5)]
                                }
                            );
                        }
                        ChapterMotionMetadata::from_samples(
                            metadata_samples(),
                            clocks,
                            origin,
                            2_000.0,
                            FusionOptions::default(),
                            bounds,
                            previous,
                        )
                    };
                    let previous = prepare(0, false, None).unwrap();
                    let continued = prepare(200_000, true, Some(&previous)).unwrap();
                    assert_eq!(
                        continued.segments[0].info.motion_segment_id,
                        previous.segments[0].info.motion_segment_id
                    );
                    assert!(prepare(0, false, Some(&previous)).is_err());
                    // Primary captures advance, but the secondary capture is
                    // first before and then exactly at its preceding final center.
                    for delay in [120_000, 140_000] {
                        let error = prepare(delay, true, Some(&previous)).err().unwrap();
                        let lens = usize::from(!reverse);
                        assert!(error
                            .to_string()
                            .contains(&format!("lens {lens} chapter capture clock")));
                    }
                }
            }
        }
    }

    #[test]
    fn metadata_initialization_uses_preroll_and_preserves_short_start_coverage() {
        for first_capture in [-10_000, 0, 10_000, 800_000] {
            let stable_ms = if first_capture == 800_000 { 300 } else { 120 };
            let mut samples = metadata_samples();
            for sample in &mut samples {
                sample.angular_velocity = [0.0; 3];
                sample.acceleration[2] = if sample.timestamp < Duration::from_millis(stable_ms) {
                    2.0
                } else {
                    1.0
                };
            }
            let clocks = metadata_clocks(ORIGIN + first_capture);
            // Bounds can extend beyond IMU coverage. Only an observation in the
            // uncovered head or tail should fail, not chapter preparation.
            let bounds = CaptureBounds::new(
                &clocks,
                &[vec![0, 1_200_000], vec![0, 1_200_000]],
                ORIGIN,
                0.0,
            )
            .unwrap();
            let motion = ChapterMotionMetadata::from_samples(
                samples,
                clocks,
                ORIGIN,
                0.0,
                FusionOptions::default(),
                bounds,
                None,
            )
            .unwrap();
            let diagnostics = motion.segments[0].attitude.as_ref().unwrap().diagnostics();
            assert!(diagnostics.initialization_start >= Duration::from_millis(stable_ms));
            let window_ms = if first_capture == 800_000 { 800 } else { 250 };
            assert!(diagnostics.initialization_end <= Duration::from_millis(window_ms));
            if first_capture < 0 {
                assert!(motion.observation(0, 0).is_err());
            } else if first_capture < 250_000 {
                assert!(motion.observation(0, 0).unwrap().acceleration_norm_error_g > 0.15);
            }
            let late = motion.observation(0, 900_000 - first_capture).unwrap();
            assert_eq!(late.up_body, [0.0, 0.0, 1.0]);
            assert_eq!(late.gravity_window_accepted_fraction, 1.0);
            assert!(late.gravity_window_samples >= 20);
            assert!(motion.observation(0, 1_200_000).is_err());
        }
    }

    #[test]
    fn metadata_initialization_retains_quality_gates_and_two_second_bound() {
        for (stable_ms, first_capture) in [(None, 800_000), (Some(2_100), 2_800_000)] {
            let samples = (0..=3000)
                .map(|ms| MotionSample {
                    timestamp: Duration::from_millis(ms),
                    acceleration: [
                        0.0,
                        0.0,
                        if stable_ms.is_some_and(|start| ms >= start) {
                            1.0
                        } else {
                            2.0
                        },
                    ],
                    angular_velocity: [0.0; 3],
                })
                .collect();
            let clocks = metadata_clocks(ORIGIN + first_capture);
            let bounds = CaptureBounds::new(&clocks, &[vec![0], vec![0]], ORIGIN, 0.0).unwrap();
            let motion = ChapterMotionMetadata::from_samples(
                samples,
                clocks,
                ORIGIN,
                0.0,
                FusionOptions::default(),
                bounds,
                None,
            )
            .unwrap();
            assert!(motion.segments[0].info.unavailable_reason.is_some());
            assert!(motion.observation(0, 0).is_err());
            assert_eq!(motion.samples().len(), 3001);
        }
    }

    #[test]
    fn metadata_preroll_does_not_extend_later_gap_initialization() {
        let mut samples = metadata_samples();
        samples.retain(|s| {
            s.timestamp <= Duration::from_millis(100) || s.timestamp >= Duration::from_millis(600)
        });
        for sample in &mut samples {
            if (Duration::from_millis(600)..Duration::from_millis(900)).contains(&sample.timestamp)
            {
                sample.acceleration[2] = 2.0;
            }
        }
        let motion = ChapterMotionMetadata::from_samples(
            samples,
            metadata_clocks(ORIGIN),
            ORIGIN,
            0.0,
            FusionOptions::default(),
            metadata_capture_bounds(ORIGIN, 800_000, 1_000_000),
            None,
        )
        .unwrap();
        assert!(motion.segments[0].info.unavailable_reason.is_none());
        assert!(motion.segments[1].info.unavailable_reason.is_some());
        assert!(motion.observation(0, 950_000).is_err());
    }

    fn metadata() -> InsvMetadata {
        InsvMetadata {
            camera_name: Some("Insta360 X5".into()),
            is_raw_gyro: Some(true),
            first_frame_timestamp: Some(FFT),
            video_pts_map_type: Some(VideoPtsMapType::ReadingInExposureFile),
            has_gyro_timestamp_adjust: Some(true),
            gyro_timestamp_adjust_ms: Some(2.0),
            imu_range: Some(ImuRange {
                accelerometer_g: 32.0,
                gyroscope_degrees_per_second: 2_000.0,
            }),
            rolling_shutter_time: Some(10.0),
            file_rotation: Some(FileRotation::Degrees0),
            crop_window: Some(CropWindow {
                source_width: 100,
                source_height: 100,
                destination_width: 80,
                destination_height: 80,
                x_offset: 0,
                y_offset: 0,
                unknown_fields: Vec::new(),
            }),
            ..InsvMetadata::default()
        }
    }

    fn gyro() -> Vec<u8> {
        let mut data = Vec::new();
        for index in 0..=400 {
            data.extend_from_slice(&(ORIGIN + index * 1_000).to_le_bytes());
            // Raw +X specific force becomes projector body +Z; raw +X gyro
            // becomes +Z yaw after the complete gyrostab-to-projector bridge.
            for value in [1_024, 0, 0, YAW_COUNTS, 0, 0] {
                data.extend_from_slice(&((32_768 + value) as u16).to_le_bytes());
            }
        }
        data
    }

    fn exposures(delay: i64) -> Vec<CameraExposureSample> {
        [
            (1_090_000, 2),
            (FFT, 10),
            (1_130_000, 4),
            (1_170_000, 20),
            (1_220_000, 2),
        ]
        .into_iter()
        .map(|(timestamp, shutter)| CameraExposureSample {
            timestamp_micros: timestamp + delay,
            shutter_speed: Duration::from_millis(shutter),
        })
        .collect()
    }

    fn prepare(
        metadata: &InsvMetadata,
        config: &StitchConfig,
        secondary: Option<Vec<CameraExposureSample>>,
    ) -> Result<FileStabilizer> {
        FileStabilizer::from_payloads(
            metadata,
            config,
            &gyro(),
            exposures(0),
            secondary,
            vec![vec![0, 33_333, 100_000]; 2],
        )
    }

    fn yaw_rate() -> f64 {
        f64::from(YAW_COUNTS) * 2_000.0_f64.to_radians() / 32_768.0
    }

    #[test]
    #[ignore = "requires original Git LFS recording"]
    fn lfs_x5_stabilization_uses_independent_native_frame_times() {
        let path = crate::recording_corpus::recording_path("x5");
        let mut reader = InsvReader::new(File::open(path).unwrap()).unwrap();
        let inspection = reader.inspect().unwrap();
        let times = reader.video_presentation_timestamps().unwrap();
        let config = StitchConfig {
            stabilization: Stabilization::DirectionLock,
            rolling_shutter: RollingShutterCorrection::Required,
            ..StitchConfig::default()
        };
        let motion = FileStabilizer::from_reader(&mut reader, &inspection, &config)
            .unwrap()
            .unwrap();
        // The first frame maps to physical exposure row 23. Independently read
        // these three rows, shutter seconds and the +1.6 ms gyro adjustment.
        // Both lenses share this recording's primary exposure table.
        for (ordinal, time, shutter) in [
            (0, 42_848_106.0, 0.01999940164387226),
            (43, 44_282_955.0, 0.029999099671840668),
            (85, 45_684_420.0, 0.029999099671840668),
        ] {
            for (lens, track) in times.iter().enumerate() {
                let center = motion.frame_center_micros(lens, track[ordinal]).unwrap()
                    + motion.camera_origin_micros as f64;
                assert!((center - (time - shutter * 500_000.0 + 1_600.0)).abs() < 0.001);
            }
        }
        let late = motion.frame_motion(times[0][85]).unwrap();
        let first = motion.frame_motion(times[0][0]).unwrap();
        assert_ne!(first.correction(), late.correction());
        assert_eq!(
            late.correction(),
            motion.frame_motion(times[0][85]).unwrap().correction()
        );
        for view in [late, first] {
            assert!(view.readout().iter().all(Option::is_some));
        }
        verify_transformed_track("x5", 74_931_227, Duration::from_millis(350));
    }

    #[test]
    #[ignore = "real camera qualification"]
    fn lfs_x6_gravity_axes_and_capture_times_match_both_native_fisheyes() {
        let path = crate::recording_corpus::recording_path("x6");
        let mut reader = InsvReader::new(std::fs::File::open(path).unwrap()).unwrap();
        let inspection = reader.inspect().unwrap();
        let times = reader.video_presentation_timestamps().unwrap();
        let mut config = StitchConfig {
            stabilization: Stabilization::DirectionLock,
            rolling_shutter: RollingShutterCorrection::Auto,
            ..StitchConfig::default()
        };
        let motion = FileStabilizer::from_reader(&mut reader, &inspection, &config)
            .unwrap()
            .unwrap();
        let readout = motion.readout.expect("qualified X6 native sensor sweep");
        assert_eq!(readout.direction, ReadoutDirection::TopToBottom);
        assert_eq!(readout.sensor_fraction, [0.0, 1.0]);
        assert!((readout.seconds - 0.01952).abs() < 1e-6);
        // Recorded ordering maps primary exposure to physical lens 1. The two
        // shutters and clocks differ even in the first synchronized frame.
        for (lens, expected_center) in [
            10_314_421.0 - 2_248.935 + 1_100.0,
            10_314_370.0 - 4_497.870 + 1_100.0,
        ]
        .into_iter()
        .enumerate()
        {
            let actual = motion.frame_center_micros(lens, times[lens][0]).unwrap()
                + motion.camera_origin_micros as f64;
            assert!((actual - expected_center).abs() < 0.001);
        }
        #[derive(Deserialize)]
        struct Observation {
            frames: [usize; 2],
            optical_rotation_rad: [f64; 3],
        }
        #[derive(Deserialize)]
        struct Reference {
            first_frame_up: [f64; 3],
            observations: Vec<Observation>,
        }
        let reference: Reference =
            serde_json::from_str(include_str!("../../tests/fixtures/x6_optical_motion.json"))
                .unwrap();
        let pose = |index: usize| {
            let center = motion.frame_center_micros(0, times[0][index]).unwrap();
            motion
                .attitude
                .pose_at(motion.relative_time(center).unwrap())
                .unwrap()
        };
        // Vertical lines in the room independently establish up, including its sign.
        assert!(pose(0).rotate_vector(reference.first_frame_up)[2] > 3.0_f64.to_radians().cos());
        for observation in reference.observations {
            let optical_axis = observation.optical_rotation_rad;
            let angle = optical_axis.iter().map(|x| x * x).sum::<f64>().sqrt();
            let optical = crate::motion::Orientation::from_axis_angle(optical_axis, angle).unwrap();
            let [first, last] = observation.frames;
            let measured = pose(first).inverse() * pose(last);
            let error = 2.0
                * (measured.inverse() * optical)
                    .w
                    .abs()
                    .clamp(0.0, 1.0)
                    .acos();
            assert!(
                error < 1.0_f64.to_radians(),
                "frames {first}..{last}: {}°",
                error.to_degrees()
            );
        }
        config.rolling_shutter = RollingShutterCorrection::Required;
        let required = FileStabilizer::from_reader(&mut reader, &inspection, &config)
            .unwrap()
            .unwrap();
        for ordinal in [0, times[0].len() / 2, times[0].len() - 1] {
            let frame = required.frame_motion(times[0][ordinal]).unwrap();
            assert!(frame.readout().iter().all(Option::is_some));
        }
        use crate::container::{
            FileCategory, FileRotation, PanoRecordTrackOrder, PanoRecordType, StreamType,
            UnknownMetadataField, UnknownMetadataValue,
        };
        let changes: [fn(&mut InsvMetadata); 8] = [
            |m| m.video_pts_map_type = Some(VideoPtsMapType::DecoderWithFirstFrameTimestamp),
            |m| m.file_rotation = Some(FileRotation::Degrees90),
            |m| m.stream_type = Some(StreamType::DualStreamTracks),
            |m| m.pano_record_track_order = Some(PanoRecordTrackOrder::Other(99)),
            |m| m.pano_record_type = Some(PanoRecordType::SplitFile),
            |m| m.file_category = Some(FileCategory::Fisheye),
            |m| m.pano_record_track_order = None,
            |m| {
                m.unknown_fields.push(UnknownMetadataField {
                    number: 80,
                    value: UnknownMetadataValue::LengthDelimited(vec![0]),
                })
            },
        ];
        for change in changes {
            let mut altered = inspection.clone();
            change(&mut altered.metadata);
            assert!(matches!(
                FileStabilizer::from_reader(&mut reader, &altered, &config),
                Err(Error::MissingCapability(_))
            ));
        }
        let mut shifted = times.clone();
        for pts in &mut shifted[1] {
            *pts += 1000;
        }
        assert!(
            !PresentationTrack::from_ticks(shifted[0].clone(), 1_000_000).same_samples(
                &PresentationTrack::from_ticks(shifted[1].clone(), 1_000_000)
            )
        );
        let mut shorter = times;
        shorter[1].pop();
        assert!(
            !PresentationTrack::from_ticks(shorter[0].clone(), 1_000_000).same_samples(
                &PresentationTrack::from_ticks(shorter[1].clone(), 1_000_000)
            )
        );
        let mut altered = inspection;
        altered.records.retain(|record| record.id != 12);
        assert!(matches!(
            FileStabilizer::from_reader(&mut reader, &altered, &config),
            Err(Error::MissingCapability(_))
        ));
    }

    #[test]
    #[ignore = "real camera qualification"]
    fn lfs_x4_motion_preserves_discontinuities_and_matches_image_rotations() {
        let directory = tempfile::tempdir().unwrap();
        let path = crate::recording_corpus::x4_with_invalid_gyro(directory.path());
        let mut sequence =
            crate::RecordingSequence::single(crate::InputSet::new(vec![path.clone()]).unwrap())
                .unwrap();
        sequence.chapters[0]
            .inspection
            .metadata
            .rolling_shutter_time = Some(1e36);
        let seek = Duration::from_millis(10_110);
        let support =
            inspect_motion_support_in_range(&sequence, &AtomicBool::new(false), seek, seek)
                .unwrap();
        assert!(support
            .check(Stabilization::DirectionLock, RollingShutterCorrection::Off)
            .is_ok());
        for policy in [
            RollingShutterCorrection::Auto,
            RollingShutterCorrection::Required,
        ] {
            assert_eq!(
                support.check(Stabilization::DirectionLock, policy),
                Err(MotionUnavailable::Readout)
            );
        }
        let mut reader = InsvReader::new(std::fs::File::open(path).unwrap()).unwrap();
        let inspection = reader.inspect().unwrap();
        let times = reader.video_presentation_timestamps().unwrap();
        let config = StitchConfig {
            stabilization: Stabilization::DirectionLock,
            rolling_shutter: RollingShutterCorrection::Off,
            ..StitchConfig::default()
        };
        let error = FileStabilizer::from_reader(&mut reader, &inspection, &config)
            .err()
            .expect("whole gyro is corrupt");
        assert!(error.to_string().contains("timestamp"), "{error}");
        let frame = |index: usize| Duration::from_micros(times[0][index] as u64);
        // No interpolation across a bad run, even when both ends have valid IMU.
        let gap = FileStabilizer::from_reader_in_range(
            &mut reader,
            &inspection,
            &config,
            None,
            Some((frame(20), frame(100))),
        )
        .err()
        .unwrap();
        assert!(gap.to_string().contains("continuous gyro coverage"));
        for (first, last) in [(0, 10), (300, 339)] {
            let motion = FileStabilizer::from_reader_in_range(
                &mut reader,
                &inspection,
                &config,
                None,
                Some((frame(first), frame(last))),
            )
            .unwrap()
            .unwrap();
            assert!(motion.frame_motion(times[0][first]).is_ok());
            assert!(motion.frame_motion(times[0][last]).is_ok());
            assert!(motion
                .warnings()
                .iter()
                .any(|warning| warning.contains("discontinuity")));
        }

        #[derive(Deserialize)]
        struct Observation {
            frames: [usize; 2],
            optical_rotation_rad: [f64; 3],
        }
        #[derive(Deserialize)]
        struct Reference {
            observations: Vec<Observation>,
        }
        let reference: Reference =
            serde_json::from_str(include_str!("../../tests/fixtures/x4_optical_motion.json"))
                .unwrap();
        let motion = FileStabilizer::from_reader_in_range(
            &mut reader,
            &inspection,
            &config,
            None,
            Some((frame(85), frame(499))),
        )
        .unwrap()
        .unwrap();
        for observation in reference.observations {
            let pose = |index: usize| {
                let center = motion.frame_center_micros(0, times[0][index]).unwrap();
                motion
                    .attitude
                    .pose_at(motion.relative_time(center).unwrap())
                    .unwrap()
            };
            let measured = pose(observation.frames[0]).inverse() * pose(observation.frames[1]);
            let axis = observation.optical_rotation_rad;
            let angle = axis.iter().map(|x| x * x).sum::<f64>().sqrt();
            let optical = crate::motion::Orientation::from_axis_angle(axis, angle).unwrap();
            let disagreement = 2.0
                * (measured.inverse() * optical)
                    .w
                    .abs()
                    .clamp(0.0, 1.0)
                    .acos();
            assert!(
                disagreement < 1.0_f64.to_radians(),
                "frames {:?} optical motion disagreement {} degrees",
                observation.frames,
                disagreement.to_degrees()
            );
        }

        // Seeking to an in-between timestamp selects the next decoded frame and
        // preserves the same heading as a reader initialized elsewhere in this run.
        let seek = frame(320) - Duration::from_micros(10);
        let point = FileStabilizer::from_reader_in_range(
            &mut reader,
            &inspection,
            &config,
            None,
            Some((seek, seek)),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            point.frame_motion(times[0][320]).unwrap().correction(),
            motion.frame_motion(times[0][320]).unwrap().correction()
        );
        assert!(point.frame_motion(times[0][0]).is_err());
    }

    #[test]
    #[ignore = "real camera qualification"]
    fn lfs_x4_altered_track_matrix_omits_auto_and_rejects_required_readout() {
        verify_transformed_track("x4", 104_956_964, Duration::from_millis(10_110));
    }

    fn verify_transformed_track(camera: &str, matrix_offset: u64, start: Duration) {
        use std::io::{SeekFrom, Write};

        let path = crate::recording_corpus::recording_path(camera);
        // Keep the real box layout, sample tables and trailer. Motion reads no
        // compressed packets, so the large mdat payload can remain a sparse hole.
        let mut source = std::fs::File::open(path).unwrap();
        let mut copy = tempfile::tempfile().unwrap();
        let mut headers = [0; 44];
        source.read_exact(&mut headers).unwrap();
        copy.write_all(&headers).unwrap();
        let movie = 36 + u64::from(u32::from_be_bytes(headers[36..40].try_into().unwrap()));
        source.seek(SeekFrom::Start(movie)).unwrap();
        copy.seek(SeekFrom::Start(movie)).unwrap();
        std::io::copy(&mut source, &mut copy).unwrap();
        // Second video track, first column of the native tkhd display matrix.
        copy.seek(SeekFrom::Start(matrix_offset)).unwrap();
        let mut word = [0; 4];
        copy.read_exact(&mut word).unwrap();
        assert_eq!(i32::from_be_bytes(word), 1 << 16);
        copy.seek(SeekFrom::Current(-4)).unwrap();
        copy.write_all(&(-65_536i32).to_be_bytes()).unwrap();
        copy.rewind().unwrap();
        let mut reader = InsvReader::new(copy).unwrap();
        let inspection = reader.inspect().unwrap();
        for policy in [
            RollingShutterCorrection::Auto,
            RollingShutterCorrection::Off,
            RollingShutterCorrection::Required,
        ] {
            let config = StitchConfig {
                stabilization: Stabilization::DirectionLock,
                rolling_shutter: policy,
                ..Default::default()
            };
            let result = FileStabilizer::from_reader_in_range(
                &mut reader,
                &inspection,
                &config,
                None,
                Some((start, start)),
            );
            if policy == RollingShutterCorrection::Required {
                let error = result
                    .err()
                    .expect("required readout needs identity transforms");
                assert!(
                    error.to_string().contains("identity track transforms"),
                    "{error}"
                );
            } else {
                let motion = result.unwrap().unwrap();
                assert!(motion.readout.is_none());
                assert_eq!(
                    motion
                        .warnings()
                        .iter()
                        .any(|w| w.contains("identity track transforms")),
                    policy == RollingShutterCorrection::Auto
                );
            }
        }
    }

    #[test]
    fn scoped_gravity_uses_the_covered_run_regardless_of_a_discarded_prefix() {
        let mut metadata = metadata();
        metadata.camera_name = Some("Insta360 X4".into());
        let config = StitchConfig {
            rolling_shutter: RollingShutterCorrection::Off,
            ..StitchConfig::default()
        };
        let prepare = |samples: &[u8], range| {
            let mut profile = CameraMotionProfile::from_metadata(&metadata).unwrap();
            // Scope recovery is independent of the optional extended search.
            profile.rules.gravity_fallback = None;
            FileStabilizer::from_payloads_scoped(
                profile,
                &metadata,
                &config,
                samples,
                ExposureTracks {
                    primary: exposures(0),
                    ..ExposureTracks::default()
                },
                vec![vec![0, 33_333, 66_667]; 2],
                None,
                range,
            )
        };
        let mut rows = gyro();
        // The first center at +97 ms precedes this run. +130 and +162 ms are covered.
        rows[109 * 20 + 14..109 * 20 + 16].copy_from_slice(&0u16.to_le_bytes());
        let early = Duration::from_micros(33_333);
        let later = Duration::from_micros(66_667);
        for bytes in [&rows[110 * 20..], &rows[109 * 20..], &rows[..]] {
            assert!(prepare(bytes, None).is_err());
            let run = prepare(bytes, Some((early, later))).unwrap();
            let point = prepare(bytes, Some((later, later))).unwrap();
            assert_eq!(run.camera_origin_micros, ORIGIN + 110_000);
            assert_eq!(
                run.attitude.diagnostics().initialization_end,
                FusionOptions::default().initialization_window
            );
            assert_eq!(
                run.frame_motion(66_667).unwrap().correction(),
                point.frame_motion(66_667).unwrap().correction()
            );
            assert_yaw(
                run.frame_motion(66_667).unwrap().correction(),
                yaw_rate() * 0.052,
            );
        }
    }

    #[test]
    fn scoped_readout_rejects_oversized_sweeps_before_range_arithmetic() {
        let mut metadata = metadata();
        metadata.camera_name = Some("Insta360 X4".into());
        let check = |metadata: &InsvMetadata, policy, pts: &[i64]| {
            FileStabilizer::from_payloads_scoped(
                CameraMotionProfile::from_metadata(metadata).unwrap(),
                metadata,
                &StitchConfig {
                    rolling_shutter: policy,
                    ..StitchConfig::default()
                },
                &gyro(),
                ExposureTracks {
                    primary: exposures(0),
                    ..ExposureTracks::default()
                },
                vec![pts.to_vec(); 2],
                None,
                Some((Duration::ZERO, Duration::ZERO)),
            )
        };
        for ms in [1e36, f64::MAX] {
            metadata.rolling_shutter_time = Some(ms);
            for pts in [&[0][..], &[0, 33_333, 66_667]] {
                for policy in [
                    RollingShutterCorrection::Auto,
                    RollingShutterCorrection::Required,
                ] {
                    assert!(matches!(
                        check(&metadata, policy, pts),
                        Err(Error::InvalidMedia(_))
                    ));
                }
                check(&metadata, RollingShutterCorrection::Off, pts).unwrap();
            }
        }
        let limit = crate::timing::MAX_EXACT_CAMERA_MICROS;
        for (origin, offset) in [
            (limit, 1.0),
            (-limit, -1.0),
            (limit, f64::MAX),
            (0, f64::NAN),
        ] {
            assert!(coverage_endpoint(origin, offset).is_err());
        }
    }

    #[test]
    fn readout_interval_uses_the_shorter_physical_clock_with_two_microseconds_allowance() {
        let mut metadata = metadata();
        let mut secondary = exposures(0);
        secondary[2].timestamp_micros = FFT + 9_998;
        for reverse in [false, true] {
            metadata.reverse_video_track_order = Some(reverse);
            metadata.rolling_shutter_time = Some(10.0);
            let supported =
                prepare(&metadata, &StitchConfig::default(), Some(secondary.clone())).unwrap();
            assert!(supported.readout.is_some());
            metadata.rolling_shutter_time = Some(10.001);
            assert!(matches!(
                prepare(&metadata, &StitchConfig::default(), Some(secondary.clone())),
                Err(Error::InvalidMedia(_))
            ));
        }
    }

    #[test]
    fn scoped_renderer_requires_shutter_coverage_only_for_selected_decoder_frames() {
        let mut metadata = metadata();
        metadata.camera_name = Some("Insta360 X4".into());
        metadata.video_pts_map_type = Some(VideoPtsMapType::DecoderWithFirstFrameTimestamp);
        let config = StitchConfig {
            stabilization: Stabilization::DirectionLock,
            rolling_shutter: RollingShutterCorrection::Off,
            ..StitchConfig::default()
        };
        let prepare = |range, shutter: Vec<_>, last_pts| {
            FileStabilizer::from_payloads_scoped(
                CameraMotionProfile::from_metadata(&metadata).unwrap(),
                &metadata,
                &config,
                &gyro(),
                ExposureTracks {
                    primary: shutter,
                    ..ExposureTracks::default()
                },
                vec![vec![0, 33_333, 66_667, last_pts]; 2],
                None,
                range,
            )
        };
        let early = Duration::from_micros(33_333);
        let later = Duration::from_micros(66_667);
        for (shutter, last_pts) in [
            (exposures(0), 200_000),
            (exposures(0)[2..].to_vec(), 100_000),
        ] {
            let inside = prepare(Some((early, later)), shutter.clone(), last_pts).unwrap();
            let seek = prepare(Some((later, later)), shutter.clone(), last_pts).unwrap();
            assert_eq!(
                inside.frame_motion(66_667).unwrap().correction(),
                seek.frame_motion(66_667).unwrap().correction()
            );
            assert!(prepare(None, shutter, last_pts)
                .err()
                .unwrap()
                .to_string()
                .contains("outside exposure coverage"));
        }
    }

    #[test]
    fn selected_gyro_rejects_a_partially_overlapping_alternate_run() {
        let mut bytes = Vec::new();
        for time in [0i64, 5, 10, 5, 7, 2_000_000, 2_001_000] {
            bytes.extend_from_slice(&time.to_le_bytes());
            bytes.extend_from_slice(&[0, 128].repeat(6));
        }
        assert!(gyro_segment(&bytes, Some((2, 8))).is_err());
        assert!(gyro_segment(&bytes, Some((5, 7))).is_err());
        assert_eq!(
            gyro_segment(&bytes, Some((2_000_050, 2_000_150)))
                .unwrap()
                .len(),
            40
        );
    }

    #[test]
    #[ignore = "real camera qualification"]
    fn lfs_x4_readout_checks_native_inputs_without_firmware_or_resolution_pins() {
        let path = crate::recording_corpus::recording_path("x4");
        let mut reader = InsvReader::new(std::fs::File::open(path).unwrap()).unwrap();
        let inspection = reader.inspect().unwrap();
        let config = StitchConfig {
            stabilization: Stabilization::DirectionLock,
            rolling_shutter: RollingShutterCorrection::Required,
            ..Default::default()
        };
        let point = Duration::from_millis(500);
        let mut prepare = |source: &InsvInspection| {
            FileStabilizer::from_reader_in_range(
                &mut reader,
                source,
                &config,
                None,
                Some((point, point)),
            )
        };
        let expected = prepare(&inspection).unwrap().unwrap().readout.unwrap();
        for firmware in [None, Some("input-contract-check".into())] {
            for width in [
                inspection.video_tracks[0].width / 2,
                inspection.video_tracks[0].width * 2,
            ] {
                let mut source = inspection.clone();
                source.metadata.firmware = firmware.clone();
                for track in &mut source.video_tracks {
                    track.width = width;
                    track.height = width;
                }
                let readout = prepare(&source).unwrap().unwrap().readout.unwrap();
                assert_eq!(readout.direction, expected.direction);
                assert_eq!(readout.sensor_fraction, expected.sensor_fraction);
                assert_eq!(readout.seconds, expected.seconds);
            }
        }
        let invalid: [fn(&mut InsvInspection); 8] = [
            |source| {
                source.video_tracks.pop();
            },
            |source| source.video_tracks[0].height += 1,
            |source| source.video_tracks[1].width += 1,
            |source| source.video_tracks[0].codec = "avc1".into(),
            |source| {
                source.metadata.file_rotation = Some(crate::container::FileRotation::Degrees90)
            },
            |source| source.metadata.crop_window = None,
            |source| source.metadata.rolling_shutter_time = Some(f64::NAN),
            |source| {
                source.records.retain(|record| record.id != 4);
            },
        ];
        for change in invalid {
            let mut source = inspection.clone();
            change(&mut source);
            assert!(prepare(&source).is_err());
        }
    }

    #[test]
    #[ignore = "real camera qualification"]
    fn lfs_x4_readout_matches_held_out_image_rays_in_both_native_tracks() {
        verify_readout_vectors(
            "x4",
            include_bytes!("../../tests/fixtures/x4-readout-vectors.bin"),
            12,
            None,
        );
    }

    #[test]
    #[ignore = "real camera qualification"]
    fn lfs_x6_readout_matches_held_out_image_rays_in_both_native_tracks() {
        verify_readout_vectors(
            "x6",
            include_bytes!("../../tests/fixtures/x6-readout-vectors.bin"),
            15,
            None,
        );
    }

    fn verify_readout_vectors(
        camera: &str,
        mut data: &[u8],
        window_count: usize,
        range: Option<(usize, usize)>,
    ) {
        let path = crate::recording_corpus::recording_path(camera);
        let mut reader = InsvReader::new(std::fs::File::open(path).unwrap()).unwrap();
        let inspection = reader.inspect().unwrap();
        let pts = reader.video_presentation_timestamps().unwrap();
        let config = StitchConfig {
            stabilization: Stabilization::DirectionLock,
            rolling_shutter: RollingShutterCorrection::Required,
            ..Default::default()
        };
        let range = range.map(|(first, last)| {
            (
                Duration::from_micros(pts[0][first] as u64),
                Duration::from_micros(pts[0][last] as u64),
            )
        });
        let width = inspection.video_tracks[0].width;
        let mut motion =
            FileStabilizer::from_reader_in_range(&mut reader, &inspection, &config, None, range)
                .unwrap()
                .unwrap();
        // Hold the gravity feedback constant at zero for the row-time comparison.
        // Short-term rotation comes from measured angular velocity; changes in
        // linear acceleration are accounted for by independent epipolar fits.
        motion.attitude = AttitudeTrack::new_with_initialization_fallback(
            &motion.samples,
            FusionOptions {
                gravity_gain: 0.0,
                ..FusionOptions::default()
            },
            Some(Duration::from_secs(4)),
        )
        .unwrap();
        fn triple(data: &mut &[u8]) -> [f64; 3] {
            std::array::from_fn(|_| number(data))
        }
        fn number(data: &mut &[u8]) -> f64 {
            let (word, rest) = data.split_at(4);
            *data = rest;
            f64::from(f32::from_le_bytes(word.try_into().unwrap()))
        }
        fn cross([a, b, c]: [f64; 3], [x, y, z]: [f64; 3]) -> [f64; 3] {
            [b * z - c * y, c * x - a * z, a * y - b * x]
        }
        fn median(vals: &mut [f64]) -> f64 {
            vals.sort_by(f64::total_cmp);
            (vals[(vals.len() - 1) / 2] + vals[vals.len() / 2]) * 0.5
        }
        let mut ratios: [[Vec<f64>; 5]; 2] =
            std::array::from_fn(|_| std::array::from_fn(|_| Vec::new()));
        for _ in 0..window_count {
            let ordinal = usize::from(u16::from_le_bytes(data[..2].try_into().unwrap()));
            data = &data[2..];
            let timestamps = [pts[0][ordinal], pts[0][ordinal + 3]];
            let frames = timestamps.map(|pts| motion.frame_motion(pts).unwrap());
            for (lens, scores) in ratios.iter_mut().enumerate() {
                let baseline: [[f64; 3]; 5] = std::array::from_fn(|_| triple(&mut data));
                let mut residuals: [Vec<f64>; 5] = std::array::from_fn(|_| Vec::new());
                let centers = timestamps.map(|pts| motion.frame_center_micros(lens, pts).unwrap());
                let pose = |time: f64| {
                    motion
                        .attitude
                        .pose_at(motion.relative_time(time).unwrap())
                        .unwrap()
                };
                let sweep = motion.readout.unwrap().seconds * 1_000_000.0;
                for _ in 0..96 {
                    let first = triple(&mut data);
                    let second = triple(&mut data);
                    let rows = [number(&mut data), number(&mut data)];
                    for (hypothesis, values) in residuals.iter_mut().enumerate() {
                        let camera = |i: usize| match hypothesis {
                            0 => pose(centers[i]),
                            1 => {
                                let table = frames[i].readout()[lens].as_ref().unwrap();
                                pose(centers[i])
                                    * table
                                        .rotation_at_source(
                                            [0.0, rows[i] * f64::from(width) - 0.5],
                                            [width, width],
                                        )
                                        .inverse()
                            }
                            2 => pose(centers[i] - (rows[i] - 0.5) * sweep),
                            3 => pose(centers[i] + (rows[i] - 1.0) * sweep),
                            _ => pose(centers[i] + rows[i] * sweep),
                        };
                        let rotated = (camera(0).inverse() * camera(1)).rotate_vector(second);
                        let n = cross(rotated, first);
                        let b = baseline[hypothesis];
                        let denom = cross(first, b)
                            .into_iter()
                            .map(|x| x * x)
                            .sum::<f64>()
                            .sqrt()
                            .max(0.05);
                        values.push(n.iter().zip(b).map(|(v, w)| v * w).sum::<f64>().abs() / denom);
                    }
                }
                let error = residuals.each_mut().map(|v| median(v));
                for (group, value) in scores.iter_mut().zip(error) {
                    group.push(value / error[0]);
                }
            }
        }
        assert!(data.is_empty());
        for lens in &mut ratios {
            let score = lens.each_mut().map(|v| median(v));
            let phase_margin = if camera == "x4" {
                score[1] * 1.05
            } else {
                1.20
            };
            assert!(
                score[1] < 0.97
                    && score[2] > 1.11
                    && score[3] > phase_margin
                    && score[4] > phase_margin,
                "relative row-time residuals {score:?}"
            );
        }
    }

    #[test]
    fn overlapping_chapter_continues_the_same_camera_clock() {
        let previous = prepare(&metadata(), &StitchConfig::default(), None).unwrap();
        let origin = ORIGIN + 300_000;
        let mut tail: Vec<_> = previous.samples[300..]
            .iter()
            .map(|sample| MotionSample {
                timestamp: sample.timestamp - Duration::from_millis(300),
                ..*sample
            })
            .collect();
        let continued = previous
            .continue_attitude(&mut tail, origin, FusionOptions::default())
            .unwrap();
        for sample in &tail {
            let expected = previous
                .attitude
                .pose_at(sample.timestamp + Duration::from_millis(300))
                .unwrap();
            let actual = continued.pose_at(sample.timestamp).unwrap();
            for axis in [[1.0, 0.0, 0.0], [0.0, 0.0, 1.0]] {
                for (actual, expected) in actual
                    .rotate_vector(axis)
                    .into_iter()
                    .zip(expected.rotate_vector(axis))
                {
                    assert!((actual - expected).abs() < 1e-10);
                }
            }
        }
        tail[1].angular_velocity[0] += 0.1;
        assert!(previous
            .continue_attitude(&mut tail, origin, FusionOptions::default())
            .unwrap_err()
            .to_string()
            .contains("conflicting"));
    }

    #[test]
    fn chapter_capture_clock_must_advance_even_when_all_gyro_samples_overlap() {
        let config = StitchConfig::default();
        let previous = prepare(&metadata(), &config, None).unwrap();
        // Cameras may retain a common gyro window across short chapters. This
        // is safe when actual frame capture times continue moving forwards.
        let mut advanced = metadata();
        advanced.first_frame_timestamp = Some(FFT + 140_000);
        let continued = FileStabilizer::from_payloads_continuing(
            &advanced,
            &config,
            &gyro(),
            exposures(140_000),
            None,
            vec![vec![0, 33_333, 100_000]; 2],
            Some(&previous),
        )
        .unwrap();
        assert_yaw(
            continued.frame_motion(0).unwrap().correction(),
            yaw_rate() * 0.237,
        );
        // Identical sensor values cannot establish continuity if both video
        // and sensor clocks restart: accepting this would repeat the old yaw.
        let error = FileStabilizer::from_payloads_continuing(
            &metadata(),
            &config,
            &gyro(),
            exposures(0),
            None,
            vec![vec![0, 33_333, 100_000]; 2],
            Some(&previous),
        )
        .err()
        .expect("repeated capture clocks must be rejected");
        assert!(error.to_string().contains("capture clock"), "{error}");
    }

    #[test]
    fn chapter_capture_clock_checks_both_lenses_after_track_reversal() {
        for reverse in [false, true] {
            let mut metadata = metadata();
            metadata.video_pts_map_type = Some(VideoPtsMapType::DecoderWithFirstFrameTimestamp);
            metadata.reverse_video_track_order = Some(reverse);
            let config = StitchConfig::default();
            let previous = FileStabilizer::from_payloads(
                &metadata,
                &config,
                &gyro(),
                exposures(0),
                None,
                vec![vec![0, 33_333], vec![0, 100_000]],
            )
            .unwrap();
            // This capture advances past the first track's last frame but is
            // earlier than the second track's last frame. Check both lenses.
            metadata.first_frame_timestamp = Some(FFT + 60_000);
            let error = FileStabilizer::from_payloads_continuing(
                &metadata,
                &config,
                &gyro(),
                exposures(0),
                None,
                vec![vec![0]; 2],
                Some(&previous),
            )
            .err()
            .expect("one overlapping lens must reject chapter continuation");
            let lens = usize::from(!reverse);
            assert!(
                error
                    .to_string()
                    .contains(&format!("lens {lens} chapter capture clock")),
                "{error}"
            );
        }
    }

    #[test]
    fn adjacent_chapter_bridges_one_sensor_interval_and_rejects_clock_reset() {
        let previous = prepare(&metadata(), &StitchConfig::default(), None).unwrap();
        let last = *previous.samples.last().unwrap();
        let mut tail: Vec<_> = (1..=10)
            .map(|index| MotionSample {
                timestamp: Duration::from_millis(index),
                ..last
            })
            .collect();
        let continued = previous
            .continue_attitude(&mut tail, ORIGIN + 400_000, FusionOptions::default())
            .unwrap();
        assert_eq!(tail[0].timestamp, Duration::ZERO);
        let before = previous
            .attitude
            .heading_at(Duration::from_millis(400))
            .unwrap();
        assert!(
            (continued.heading_at(Duration::from_millis(10)).unwrap() - before - yaw_rate() * 0.01)
                .abs()
                < 1e-10
        );
        let mut reset = tail.clone();
        assert!(previous
            .continue_attitude(&mut reset, 0, FusionOptions::default())
            .is_err());
        let mut gap: Vec<_> = tail
            .into_iter()
            .skip(1)
            .map(|sample| MotionSample {
                timestamp: sample.timestamp + Duration::from_secs(1),
                ..sample
            })
            .collect();
        assert!(previous
            .continue_attitude(&mut gap, ORIGIN + 400_000, FusionOptions::default())
            .is_err());
    }

    fn assert_yaw(orientation: Orientation, radians: f64) {
        let ray = orientation.rotate_vector([1.0, 0.0, 0.0]);
        assert!(
            (ray[0] - radians.cos()).abs() < 1e-9,
            "{ray:?} vs {radians}"
        );
        assert!(
            (ray[1] - radians.sin()).abs() < 1e-9,
            "{ray:?} vs {radians}"
        );
        assert!(ray[2].abs() < 1e-9);
    }

    #[test]
    fn exposure_trim_follows_physical_channels_before_track_reversal() {
        use crate::timing::exposure::TrimOffsets;

        let mut metadata = metadata();
        metadata.reverse_video_track_order = Some(true);
        let config = StitchConfig {
            stabilization: Stabilization::DirectionLock,
            rolling_shutter: RollingShutterCorrection::Off,
            ..StitchConfig::default()
        };
        let prepare = |primary, secondary| {
            FileStabilizer::from_payloads_scoped(
                CameraMotionProfile::from_metadata(&metadata).unwrap(),
                &metadata,
                &config,
                &gyro(),
                ExposureTracks {
                    primary: exposures(0),
                    secondary,
                    trim: TrimOffsets {
                        primary: Some(primary),
                        secondary: Some(0),
                    },
                    discarded: [2, 0],
                },
                vec![vec![0, 33_333, 100_000]; 2],
                None,
                None,
            )
        };
        let motion = prepare(1, Some(exposures(51))).unwrap();
        let center = |motion: &FileStabilizer, lens, pts| {
            motion.frame_center_micros(lens, pts).unwrap() + motion.camera_origin_micros as f64
        };
        // Secondary row 1, primary rows 2 and 4. Apply the +2 ms IMU
        // adjustment and subtract half the shutter exactly once.
        assert_eq!(center(&motion, 0, 0), 1_097_051.0);
        assert_eq!(center(&motion, 1, 0), 1_130_000.0);
        assert_eq!(center(&motion, 1, 100_000), 1_221_000.0);
        assert!(motion
            .warnings()
            .iter()
            .any(|s| s.contains("omitted 2") && s.contains("record 4")));
        let shared = prepare(1, None).unwrap();
        assert_eq!(center(&shared, 0, 0), 1_130_000.0);
        assert_eq!(center(&shared, 1, 0), 1_130_000.0);
        assert!(prepare(2, None).is_err());
    }

    #[test]
    fn exposure_mapping_applies_offset_and_midpoint_once_and_retains_seek_anchor() {
        let config = StitchConfig {
            rolling_shutter: RollingShutterCorrection::Off,
            ..StitchConfig::default()
        };
        let stabilizer = prepare(&metadata(), &config, None).unwrap();
        // First center = FFT + 2 ms gyro delta - 10 ms shutter / 2.
        // Third VFR frame uses the recorded 1.17 s exposure, despite PTS=0.1 s.
        for (pts, expected_seconds) in [
            (100_000, 0.162),
            (0, 0.097),
            (33_333, 0.130),
            (100_000, 0.162),
        ] {
            let motion = stabilizer.frame_motion(pts).unwrap();
            assert_yaw(motion.correction(), yaw_rate() * expected_seconds);
            assert!(motion.readout().iter().all(Option::is_none));
        }
        assert!(stabilizer.frame_motion(-1).is_err());
        assert!(stabilizer.frame_motion(100_001).is_err());
    }

    #[test]
    fn readout_uses_active_resolution_and_centered_per_lens_camera_times() {
        let config = StitchConfig {
            rolling_shutter: RollingShutterCorrection::Required,
            ..StitchConfig::default()
        };
        let stabilizer = prepare(&metadata(), &config, Some(exposures(2_000))).unwrap();
        let motion = stabilizer.frame_motion(0).unwrap();
        for lens in 0..2 {
            let table = motion.readout()[lens].as_ref().unwrap();
            assert_eq!(table.direction(), ReadoutDirection::TopToBottom);
            assert_eq!(table.sensor_fraction(), [0.0, 1.0]);
            assert_eq!(table.poses().len(), READOUT_POSES);
            for fraction in [0.0, 0.1, 0.5, 0.9, 1.0] {
                assert_yaw(
                    table.rotation_at_fraction(fraction),
                    yaw_rate() * ((0.5 - fraction) * 0.010 - lens as f64 * 0.002),
                );
            }
        }
        assert_yaw(motion.correction(), yaw_rate() * 0.097);
    }

    #[test]
    fn multi_track_order_cannot_exchange_single_stream_exposure_clocks() {
        let config = StitchConfig {
            rolling_shutter: RollingShutterCorrection::Off,
            ..StitchConfig::default()
        };
        // One PTS table can drive both split-file or packed lens views.
        // Record 12 trails record 4 by 2 ms. Lens A still owns record 4.
        for (camera, range) in [
            ("Insta360 X5", None),
            ("Insta360 X4", Some((Duration::ZERO, Duration::ZERO))),
        ] {
            let metadata = InsvMetadata {
                camera_name: Some(camera.into()),
                reverse_video_track_order: Some(true),
                ..metadata()
            };
            let stabilizer = FileStabilizer::from_payloads_scoped(
                CameraMotionProfile::from_metadata(&metadata).unwrap(),
                &metadata,
                &config,
                &gyro(),
                ExposureTracks {
                    primary: exposures(0),
                    secondary: Some(exposures(2_000)),
                    ..ExposureTracks::default()
                },
                vec![vec![0, 33_333, 100_000]],
                None,
                range,
            )
            .unwrap();
            assert_eq!(stabilizer.clocks[0].record_id(), Some(4));
            assert_eq!(stabilizer.clocks[1].record_id(), Some(12));
            let motion = stabilizer.frame_motion(0).unwrap();
            assert_yaw(motion.correction(), yaw_rate() * 0.097);
            assert_yaw(
                motion.readout()[1].as_ref().unwrap().poses()[0],
                yaw_rate() * -0.002,
            );
        }
    }

    #[test]
    fn track_order_and_secondary_global_capture_time_are_preserved_with_readout_off() {
        let config = StitchConfig {
            rolling_shutter: RollingShutterCorrection::Off,
            ..StitchConfig::default()
        };
        let mut metadata = metadata();
        for reverse in [false, true] {
            metadata.reverse_video_track_order = Some(reverse);
            let stabilizer = prepare(&metadata, &config, Some(exposures(2_000))).unwrap();
            let motion = stabilizer.frame_motion(0).unwrap();
            assert_yaw(
                motion.correction(),
                yaw_rate() * if reverse { 0.099 } else { 0.097 },
            );
            assert!(motion.readout()[0].is_none());
            let secondary = motion.readout()[1].as_ref().unwrap();
            assert_eq!(secondary.poses().len(), 2);
            assert_yaw(
                secondary.poses()[0],
                yaw_rate() * if reverse { 0.002 } else { -0.002 },
            );
        }
    }

    #[test]
    fn flowstate_preserves_yaw_while_direction_lock_fixes_world_heading() {
        let flowstate = StitchConfig {
            stabilization: Stabilization::FlowState,
            rolling_shutter: RollingShutterCorrection::Off,
            ..StitchConfig::default()
        };
        let stabilizer = prepare(&metadata(), &flowstate, None).unwrap();
        for pts in [0, 33_333, 100_000] {
            assert_yaw(stabilizer.frame_motion(pts).unwrap().correction(), 0.0);
        }
    }

    #[test]
    fn automatic_readout_reports_missing_geometry_and_required_readout_fails() {
        let mut metadata = metadata();
        metadata.crop_window = None;
        let automatic = prepare(&metadata, &StitchConfig::default(), None).unwrap();
        assert!(automatic.readout.is_none());
        assert!(automatic
            .warnings()
            .iter()
            .any(|warning| warning.contains("rolling-shutter correction omitted")));
        let required = StitchConfig {
            rolling_shutter: RollingShutterCorrection::Required,
            ..StitchConfig::default()
        };
        assert!(prepare(&metadata, &required, None).is_err());
    }

    #[test]
    fn decoder_pts_modes_use_camera_exposure_shutter_and_valid_adjustment_flag() {
        let config = StitchConfig {
            rolling_shutter: RollingShutterCorrection::Off,
            ..StitchConfig::default()
        };
        for mode in [
            VideoPtsMapType::Unknown,
            VideoPtsMapType::DecoderWithFirstFrameTimestamp,
        ] {
            let mut metadata = metadata();
            metadata.video_pts_map_type = Some(mode);
            metadata.has_gyro_timestamp_adjust = Some(false);
            let stabilizer = prepare(&metadata, &config, None).unwrap();
            // Decode time .1 s is camera1.2 s; last preceding exposure has20ms shutter.
            assert_yaw(
                stabilizer.frame_motion(100_000).unwrap().correction(),
                yaw_rate() * 0.190,
            );
        }
        let mut metadata = metadata();
        metadata.has_gyro_timestamp_adjust = None;
        assert!(prepare(&metadata, &config, None).is_err());
        metadata.video_pts_map_type = Some(VideoPtsMapType::Other(3));
        assert!(prepare(&metadata, &config, None).is_err());
    }

    #[test]
    fn leading_presentation_delay_does_not_change_capture_time_in_any_supported_mode() {
        let config = StitchConfig {
            rolling_shutter: RollingShutterCorrection::Off,
            ..StitchConfig::default()
        };
        for mode in [
            VideoPtsMapType::Unknown,
            VideoPtsMapType::DecoderWithFirstFrameTimestamp,
            VideoPtsMapType::ReadingInExposureFile,
        ] {
            let mut metadata = metadata();
            metadata.video_pts_map_type = Some(mode);
            let original = prepare(&metadata, &config, None).unwrap();
            let delayed = FileStabilizer::from_payloads(
                &metadata,
                &config,
                &gyro(),
                exposures(0),
                None,
                vec![vec![40_000, 73_333, 140_000]; 2],
            )
            .unwrap();
            for pts in [0, 33_333, 100_000] {
                assert_eq!(
                    original.frame_motion(pts).unwrap().correction(),
                    delayed.frame_motion(pts + 40_000).unwrap().correction()
                );
            }
        }
    }

    #[test]
    fn automatic_readout_does_not_hide_malformed_or_impossible_timing() {
        use crate::container::{UnknownMetadataField, UnknownMetadataValue};
        let mut invalid = metadata();
        invalid.crop_window = None;
        invalid.rolling_shutter_time = Some(100_000.0);
        assert!(matches!(
            prepare(&invalid, &StitchConfig::default(), None),
            Err(Error::InvalidMedia(_))
        ));
        for value in [f64::NAN, f64::INFINITY, -1.0] {
            invalid.rolling_shutter_time = Some(value);
            assert!(matches!(
                prepare(&invalid, &StitchConfig::default(), None),
                Err(Error::InvalidMedia(_))
            ));
        }
        for tag in [24, 25, 28, 29, 30, 59, 62, 64, 65, 133] {
            let mut invalid = metadata();
            invalid.unknown_fields.push(UnknownMetadataField {
                number: tag,
                value: UnknownMetadataValue::LengthDelimited(vec![0]),
            });
            assert!(prepare(&invalid, &StitchConfig::default(), None).is_err());
        }
        let mut timelapse = metadata();
        timelapse.timelapse_interval_ms = Some(1_000);
        assert!(matches!(
            prepare(&timelapse, &StitchConfig::default(), None),
            Err(Error::MissingCapability(_))
        ));
        for capture_type in [0, 2, 6, 8, 9] {
            let mut recorded = metadata();
            recorded.recording_group = Some(crate::container::RecordingGroup {
                capture_type,
                ..Default::default()
            });
            assert!(recorded.timelapse_duration().is_none());
            let result = prepare(&recorded, &StitchConfig::default(), None);
            if matches!(capture_type, 0 | 6) {
                result.unwrap();
            } else {
                assert!(matches!(result, Err(Error::MissingCapability(_))));
            }
        }
    }

    #[test]
    fn zero_readout_keeps_global_motion_without_redundant_sensor_tables() {
        let mut metadata = metadata();
        metadata.rolling_shutter_time = Some(0.0);
        let config = StitchConfig {
            rolling_shutter: RollingShutterCorrection::Required,
            ..StitchConfig::default()
        };
        let stabilizer = prepare(&metadata, &config, None).unwrap();
        let motion = stabilizer.frame_motion(0).unwrap();
        assert_yaw(motion.correction(), yaw_rate() * 0.097);
        assert!(motion.readout().iter().all(Option::is_none));
    }

    #[test]
    fn large_camera_origins_preserve_fractional_capture_and_readout_times() {
        let limit = 1_i64 << 53;
        let config = StitchConfig {
            rolling_shutter: RollingShutterCorrection::Required,
            ..StitchConfig::default()
        };
        for mode in [
            VideoPtsMapType::DecoderWithFirstFrameTimestamp,
            VideoPtsMapType::ReadingInExposureFile,
        ] {
            let mut metadata = metadata();
            metadata.video_pts_map_type = Some(mode);
            let mut primary = exposures(0);
            primary[1].shutter_speed = Duration::from_nanos(10_000_501);
            let original = FileStabilizer::from_payloads(
                &metadata,
                &config,
                &gyro(),
                primary.clone(),
                None,
                vec![vec![0, 33_333, 100_000]; 2],
            )
            .unwrap();
            for origin in [-limit, limit - 500_000] {
                let shift = origin - ORIGIN;
                let mut shifted_metadata = metadata.clone();
                shifted_metadata.first_frame_timestamp = Some(FFT + shift);
                let mut shifted_gyro = gyro();
                for sample in shifted_gyro.chunks_exact_mut(20) {
                    let timestamp = i64::from_le_bytes(sample[..8].try_into().unwrap());
                    sample[..8].copy_from_slice(&(timestamp + shift).to_le_bytes());
                }
                let mut shifted_exposures = primary.clone();
                for sample in &mut shifted_exposures {
                    sample.timestamp_micros += shift;
                }
                let shifted = FileStabilizer::from_payloads(
                    &shifted_metadata,
                    &config,
                    &shifted_gyro,
                    shifted_exposures,
                    None,
                    vec![vec![0, 33_333, 100_000]; 2],
                )
                .unwrap();
                for pts in [0, 33_333, 60_000, 100_000] {
                    let expected = original.frame_motion(pts).unwrap();
                    let actual = shifted.frame_motion(pts).unwrap();
                    assert_eq!(actual.correction(), expected.correction());
                    for lens in 0..2 {
                        assert_eq!(
                            actual.readout()[lens].as_ref().unwrap().poses(),
                            expected.readout()[lens].as_ref().unwrap().poses()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn rejects_camera_clocks_outside_exact_integer_microseconds() {
        let limit = 1_i64 << 53;
        for timestamp in [-limit - 1, limit + 1, i64::MIN, i64::MAX] {
            let mut gyro_payload = gyro();
            gyro_payload[..8].copy_from_slice(&timestamp.to_le_bytes());
            let error = FileStabilizer::from_payloads(
                &metadata(),
                &StitchConfig::default(),
                &gyro_payload,
                exposures(0),
                None,
                vec![vec![0, 33_333, 100_000]; 2],
            )
            .err()
            .unwrap();
            assert!(error.to_string().contains("exact microsecond range"));
            let mut metadata = metadata();
            metadata.first_frame_timestamp = Some(timestamp);
            assert!(prepare(&metadata, &StitchConfig::default(), None).is_err());
        }
    }

    #[test]
    fn raw_saturation_nonmonotonic_preroll_and_large_gaps_fail_preparation() {
        let mut clipped = gyro();
        clipped[14..16].copy_from_slice(&0_u16.to_le_bytes());
        let mut nonmonotonic = gyro();
        nonmonotonic[20..28].copy_from_slice(&(ORIGIN - 1).to_le_bytes());
        let mut gap = gyro();
        gap.drain(100 * 20..250 * 20);
        for (payload, expected) in [
            (clipped, "saturation"),
            (nonmonotonic, "pre-roll"),
            (gap, "gap"),
        ] {
            let error = FileStabilizer::from_payloads(
                &metadata(),
                &StitchConfig::default(),
                &payload,
                exposures(0),
                None,
                vec![vec![0, 33_333, 100_000]; 2],
            )
            .err()
            .unwrap();
            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    #[test]
    fn disabled_stabilization_does_not_read_telemetry() {
        let mut reader = InsvReader::new(Cursor::new(Vec::<u8>::new())).unwrap();
        let inspection = InsvInspection {
            boxes: Vec::new(),
            records: Vec::new(),
            metadata: InsvMetadata::default(),
            video_tracks: Vec::new(),
            audio_track_count: 0,
            duration: None,
            fps: None,
            trailer: crate::TrailerInfo {
                offset: 0,
                size: 0,
                version: 0,
                record_count: 0,
            },
        };
        let mut config = StitchConfig {
            stabilization: Stabilization::Off,
            ..StitchConfig::default()
        };
        assert!(
            FileStabilizer::from_reader(&mut reader, &inspection, &config)
                .unwrap()
                .is_none()
        );
        config.rolling_shutter = RollingShutterCorrection::Required;
        assert!(FileStabilizer::from_reader(&mut reader, &inspection, &config).is_err());
    }
}
