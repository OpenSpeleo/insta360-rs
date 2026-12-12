//! File-level camera-clock alignment and gravity-referenced stabilization.

use std::io::{Read, Seek};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::container::{InsvInspection, InsvMetadata, RecordInfo, VideoPtsMapType};
use crate::motion::profile::CameraMotionProfile;
use crate::motion::{
    decode_motion_record, AttitudeTrack, FrameMotion, FusionOptions, MotionSample,
    ReadoutDirection, ReadoutPoseTable,
};
use crate::profile::recordings::{NativeCapture, ReadoutPolicy};
use crate::telemetry::{decode_camera_exposure_record, CameraExposureSample};
use crate::timing::{gyro_adjustment_micros, validate_camera_timestamp, ExposureTimeline};
use crate::{Error, InsvReader, Result, RollingShutterCorrection, Stabilization, StitchConfig};

const MAX_GYRO_BYTES: u64 = 5_000_000 * 20;
const MAX_EXPOSURE_BYTES: u64 = 10_000_000 * 16;
const READOUT_POSES: usize = 129;

/// Source telemetry support, independent of decoders, calibration and render resources.
/// An absent error proves the corresponding motion preparation for every chapter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MotionSupport {
    pub stabilization_error: Option<String>,
    pub rolling_shutter_error: Option<String>,
}

impl crate::RecordingSequence {
    /// Whether a requested interval can qualify a continuous part of a damaged
    /// IMU record independently. This metadata-only check does not read the file.
    pub fn supports_scoped_motion(&self) -> bool {
        let [chapter] = self.chapters.as_slice() else {
            return false;
        };
        chapter
            .inspection
            .metadata
            .camera_name
            .as_deref()
            .and_then(crate::profile::camera_profile_for_name)
            .and_then(|profile| profile.recording_formats().motion)
            .is_some_and(|motion| motion.scoped_gravity_window_secs.is_some())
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
    inspect_motion_support_scoped(sequence, cancel, None)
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
    if start > end {
        return Err(Error::InvalidMedia(
            "motion interval ends before its start".into(),
        ));
    }
    let range = sequence.supports_scoped_motion().then_some((start, end));
    inspect_motion_support_scoped(sequence, cancel, range)
}

fn inspect_motion_support_scoped(
    sequence: &crate::RecordingSequence,
    cancel: &AtomicBool,
    range: Option<(Duration, Duration)>,
) -> Result<MotionSupport> {
    fn prepare(
        sequence: &crate::RecordingSequence,
        cancel: &AtomicBool,
        range: Option<(Duration, Duration)>,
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
        for chapter in &sequence.chapters {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            let path = &chapter.inputs.paths()[0];
            let file =
                std::fs::File::open(path).map_err(|error| crate::error::io_error(path, error))?;
            let mut reader = InsvReader::new(file)?;
            let next = FileStabilizer::from_reader_in_range(
                &mut reader,
                &chapter.inspection,
                &config,
                previous.as_ref(),
                range,
            );
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            previous = next?;
        }
        Ok(())
    }
    let rolling_shutter_error =
        match prepare(sequence, cancel, range, RollingShutterCorrection::Required) {
            Ok(()) => {
                return Ok(MotionSupport {
                    stabilization_error: None,
                    rolling_shutter_error: None,
                })
            }
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(error) => Some(error.to_string()),
        };
    let stabilization_error = match prepare(sequence, cancel, range, RollingShutterCorrection::Off)
    {
        Ok(()) => None,
        Err(Error::Cancelled) => return Err(Error::Cancelled),
        Err(error) => Some(error.to_string()),
    };
    Ok(MotionSupport {
        stabilization_error,
        rolling_shutter_error,
    })
}

#[derive(Clone)]
enum FrameClock {
    Exposure(ExposureTimeline),
    Decoder {
        first_frame_micros: i64,
        first_pts_micros: i64,
        exposures: Vec<CameraExposureSample>,
    },
}

impl FrameClock {
    fn exposure_at(&self, pts_micros: i64, origin_micros: i64) -> Result<(f64, Duration)> {
        match self {
            Self::Exposure(timeline) => Ok((
                timeline.timestamp_micros_from_origin_at_pts(pts_micros, origin_micros)?,
                timeline.shutter_speed_at_pts(pts_micros)?,
            )),
            Self::Decoder {
                first_frame_micros,
                first_pts_micros,
                exposures,
            } => {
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
                    return Err(Error::InvalidMedia(
                        "decoded frame is outside exposure coverage".into(),
                    ));
                }
                Ok((
                    (i128::from(camera_micros) - i128::from(origin_micros)) as f64,
                    exposures[index - 1].shutter_speed,
                ))
            }
        }
    }
}

#[derive(Clone, Copy)]
struct SensorReadout {
    seconds: f64,
    direction: ReadoutDirection,
    sensor_fraction: [f64; 2],
}

pub(super) struct FileStabilizer {
    attitude: AttitudeTrack,
    // Only adjacent chapters are retained while preparing the next one. Keeping
    // original normalized samples lets us verify duplicated boundary telemetry.
    samples: Vec<MotionSample>,
    clocks: [FrameClock; 2],
    camera_origin_micros: i64,
    last_capture_micros: [f64; 2],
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

    pub(super) fn from_reader_in_range<R: Read + Seek>(
        reader: &mut InsvReader<R>,
        inspection: &InsvInspection,
        config: &StitchConfig,
        previous: Option<&Self>,
        range: Option<(Duration, Duration)>,
    ) -> Result<Option<Self>> {
        if config.stabilization == Stabilization::Off {
            if config.rolling_shutter == RollingShutterCorrection::Required {
                return Err(Error::InvalidMedia(
                    "required rolling-shutter correction conflicts with disabled stabilization"
                        .into(),
                ));
            }
            return Ok(None);
        }
        // Validate the camera convention before reading large telemetry payloads.
        let mut profile = CameraMotionProfile::from_metadata(&inspection.metadata)?;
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
        let primary = unique_record(&inspection.records, 4)?.ok_or_else(|| {
            Error::MissingCapability("stabilization requires an embedded exposure record".into())
        })?;
        let secondary = unique_record(&inspection.records, 12)?;
        for record in [Some(gyro), Some(primary), secondary].into_iter().flatten() {
            if record.format != 0 {
                return Err(Error::MissingCapability(format!(
                    "telemetry record {} has unsupported format {}",
                    record.id, record.format
                )));
            }
        }
        let qualify_readout = match profile.rules.readout {
            ReadoutPolicy::Native(mode) => {
                config.rolling_shutter != RollingShutterCorrection::Off
                    && mode.matches_metadata(&inspection.metadata)
                    && native_tracks(inspection, mode)
            }
            _ => false,
        };
        let (presentation, identity_display) =
            reader.video_timing(qualify_readout || profile.rules.capture.is_some())?;
        let native_dual_30fps = identity_display
            && presentation.len() == 2
            && presentation.iter().all(|track| {
                track.len() > 1
                    && track
                        .windows(2)
                        .all(|pair| matches!(pair[1].checked_sub(pair[0]), Some(33_366 | 33_367)))
            });
        profile.native_readout = qualify_readout && native_dual_30fps;
        if let Some(mode) = profile.rules.capture {
            if !(native_dual_30fps
                && secondary.is_some()
                && !inspection.records.iter().any(|record| record.id == 15)
                && native_tracks(inspection, mode)
                && synchronized_presentation(&presentation))
            {
                return Err(Error::MissingCapability(format!(
                    "{:?} stabilization requires synchronized dual {}-square HEVC tracks at 30000/1001 fps, with identity track transforms, one IMU and both exposure records",
                    profile.model, mode.lens_width)));
            }
        }
        let gyro_payload = reader.read_record_payload(gyro, MAX_GYRO_BYTES)?;
        let primary_payload = reader.read_record_payload(primary, MAX_EXPOSURE_BYTES)?;
        let primary = decode_camera_exposure_record(&primary_payload, &inspection.metadata)?;
        let secondary = secondary
            .map(|record| reader.read_record_payload(record, MAX_EXPOSURE_BYTES))
            .transpose()?
            .map(|payload| decode_camera_exposure_record(&payload, &inspection.metadata))
            .transpose()?;
        Self::from_payloads_scoped(
            profile,
            &inspection.metadata,
            config,
            &gyro_payload,
            primary,
            secondary,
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
            primary,
            secondary,
            presentation,
            previous,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn from_payloads_scoped(
        profile: CameraMotionProfile,
        metadata: &InsvMetadata,
        config: &StitchConfig,
        gyro_payload: &[u8],
        primary: Vec<CameraExposureSample>,
        secondary: Option<Vec<CameraExposureSample>>,
        mut presentation: Vec<Vec<i64>>,
        previous: Option<&Self>,
        range: Option<(Duration, Duration)>,
    ) -> Result<Self> {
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
        if primary.is_empty() || secondary.as_ref().is_some_and(Vec::is_empty) {
            return Err(Error::InvalidMedia(
                "stabilization exposure records are empty".into(),
            ));
        }
        for sample in primary.iter().chain(secondary.iter().flatten()) {
            validate_camera_timestamp(sample.timestamp_micros)?;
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
        if presentation.len() == 1 {
            presentation.push(presentation[0].clone());
        }
        let shared_exposures = secondary.is_none();
        // The vendor converter uses the primary exposure clock when the
        // requested lens has no secondary exposure record.
        let secondary = secondary.unwrap_or_else(|| primary.clone());
        let build_clock = |exposures: Vec<CameraExposureSample>, pts: &[i64]| {
            if exposure_mapping {
                ExposureTimeline::new(&exposures, first_frame_micros, pts).map(FrameClock::Exposure)
            } else {
                Ok(FrameClock::Decoder {
                    first_frame_micros,
                    first_pts_micros: pts[0],
                    exposures,
                })
            }
        };
        let mut clocks = [
            build_clock(primary, &presentation[0])?,
            build_clock(secondary, &presentation[1])?,
        ];
        let minimum_camera_interval = clocks
            .iter()
            .zip(&presentation)
            .filter_map(|(clock, pts)| match clock {
                FrameClock::Exposure(timeline) => timeline.minimum_frame_interval_micros(),
                FrameClock::Decoder { .. } => {
                    pts.windows(2).map(|pair| pair[1].abs_diff(pair[0])).min()
                }
            })
            .min()
            .map(|micros| micros as f64 / 1_000_000.0);
        if metadata.reverse_video_track_order == Some(true) {
            clocks.swap(0, 1);
            presentation.swap(0, 1);
        }

        // Build exposure clocks from the complete sample tables first so trimming the
        // requested presentation interval never moves its frame-to-exposure anchor.
        let (camera_start, first_shutter) =
            clocks[0].exposure_at(presentation[0][0], first_frame_micros)?;
        let recording_first_center =
            camera_start + gyro_adjust_micros - first_shutter.as_secs_f64() * 500_000.0;
        let mut warnings = Vec::new();
        let mut bounded_camera_interval = None;
        if let Some((start, end)) = range
            .filter(|_| previous.is_none() && profile.rules.scoped_gravity_window_secs.is_some())
        {
            let mut first = f64::INFINITY;
            let mut last = f64::NEG_INFINITY;
            for (lens, pts) in presentation.iter_mut().enumerate() {
                let origin = pts[0];
                let relative = |value: i64| i128::from(value) - i128::from(origin);
                let lo = pts.partition_point(|&value| relative(value) < start.as_micros() as i128);
                let hi = pts.partition_point(|&value| relative(value) <= end.as_micros() as i128);
                // Point seeks present the first source frame at or after the cursor.
                let hi = if start == end && lo < pts.len() {
                    hi.max(lo + 1)
                } else {
                    hi
                };
                let selected = pts.get(lo..hi).filter(|s| !s.is_empty()).ok_or_else(|| {
                    Error::InvalidMedia("selected motion interval contains no source frames".into())
                })?;
                for &timestamp in selected {
                    let (clock, shutter) =
                        clocks[lens].exposure_at(timestamp, first_frame_micros)?;
                    let center = clock + gyro_adjust_micros - shutter.as_secs_f64() * 500_000.0;
                    first = first.min(center);
                    last = last.max(center);
                }
                *pts = selected.to_vec();
            }
            let readout_margin = if config.rolling_shutter == RollingShutterCorrection::Off {
                0.0
            } else {
                profile
                    .readout_profile(metadata)
                    .map_or(0.0, |(_, _, seconds)| seconds * 500_000.0)
            };
            bounded_camera_interval = Some((
                i128::from(first_frame_micros) + (first - readout_margin).floor() as i128,
                i128::from(first_frame_micros) + (last + readout_margin).ceil() as i128,
            ));
        }
        let selected_gyro = gyro_segment(gyro_payload, bounded_camera_interval)?;
        if selected_gyro.len() != gyro_payload.len() {
            warnings.push("gyro discontinuity outside the selected interval; heading is relative to the retained continuous motion segment".into());
        }
        let first_gyro_micros = i64::from_le_bytes(selected_gyro[..8].try_into().unwrap());
        let previous_end_micros = previous.map(Self::last_sample_camera_time).transpose()?;
        let camera_origin_micros =
            previous_end_micros.map_or(first_gyro_micros, |end| first_gyro_micros.min(end));

        // Decode onto one nonnegative camera clock, retaining pre-roll. The
        // public media-relative decoder keeps its mode-2 guard; only this path
        // supplies the verified exposure mapping and applies the offset once.
        let mut normalized_metadata = metadata.clone();
        normalized_metadata.first_frame_timestamp = Some(camera_origin_micros);
        normalized_metadata.gyro_timestamp_adjust_ms = Some(0.0);
        normalized_metadata.video_pts_map_type =
            Some(VideoPtsMapType::DecoderWithFirstFrameTimestamp);
        let mut samples = decode_motion_record(selected_gyro, &normalized_metadata)?;
        profile.normalize_samples(&mut samples)?;
        let capture_at = |lens: usize, pts: i64| -> Result<f64> {
            let (timestamp, shutter) = clocks[lens].exposure_at(pts, camera_origin_micros)?;
            Ok(timestamp + gyro_adjust_micros - shutter.as_secs_f64() * 500_000.0)
        };
        let mut first_capture = f64::INFINITY;
        let mut last_capture_micros = [0.0; 2];
        for lens in 0..2 {
            let first = capture_at(lens, presentation[lens][0])?;
            first_capture = first_capture.min(first);
            last_capture_micros[lens] = capture_at(
                lens,
                *presentation[lens].last().expect("validated video PTS"),
            )?;
            if let Some(previous) = previous {
                // Subtract integer origins before converting to preserve fractional
                // shutter centers even near the exact camera-clock limits.
                let previous_origin =
                    i128::from(previous.camera_origin_micros) - i128::from(camera_origin_micros);
                if first <= previous_origin as f64 + previous.last_capture_micros[lens] {
                    return Err(Error::InvalidMedia(format!(
                        "lens {lens} chapter capture clock repeats or moves backwards"
                    )));
                }
            }
        }
        // Initial heading for this run must be independent of the point the user
        // happens to seek. An isolated post-gap run has its own initial heading.
        if profile.rules.scoped_gravity_window_secs.is_some() {
            first_capture = (i128::from(first_frame_micros) - i128::from(camera_origin_micros))
                as f64
                + recording_first_center;
        }
        let initialization_window =
            if previous.is_some() || selected_gyro.as_ptr() != gyro_payload.as_ptr() {
                FusionOptions::default().initialization_window
            } else {
                Duration::try_from_secs_f64((first_capture / 1_000_000.0).min(2.0)).map_err(
                    |_| Error::InvalidMedia("no gyro pre-roll precedes the first capture".into()),
                )?
            };
        // X4 can start without a full gravity pre-roll. First try the shortest
        // qualified initial window, then extend the search within the same run.
        let extended_initialization = profile
            .rules
            .scoped_gravity_window_secs
            .map(|seconds| Duration::from_secs(u64::from(seconds)));
        let options = FusionOptions {
            initialization_window: if extended_initialization.is_some() {
                initialization_window.max(FusionOptions::default().minimum_initialization_duration)
            } else {
                initialization_window
            },
            max_angular_speed_rad_s: metadata
                .imu_range
                .unwrap()
                .gyroscope_degrees_per_second
                .to_radians()
                * 3.0_f64.sqrt(),
            ..FusionOptions::default()
        };
        let attitude = if let Some(previous) = previous {
            previous.continue_attitude(&mut samples, camera_origin_micros, options)?
        } else {
            AttitudeTrack::new_with_initialization_fallback(
                &samples,
                options,
                extended_initialization,
            )?
        };
        let readout = if config.rolling_shutter == RollingShutterCorrection::Off {
            None
        } else {
            let resolved = (|| {
                let seconds = profile.rolling_readout_seconds()?;
                if minimum_camera_interval.is_some_and(|interval| seconds > interval + 0.000002) {
                    return Err(Error::InvalidMedia(
                        "sensor readout duration exceeds the recorded exposure frame interval"
                            .into(),
                    ));
                }
                if seconds * (options.max_angular_speed_rad_s + options.gravity_gain)
                    / (READOUT_POSES - 1) as f64
                    >= std::f64::consts::FRAC_PI_2
                {
                    return Err(Error::MissingCapability("sensor readout cannot preserve angular winding within the bounded pose table".into()));
                }
                let (direction, sensor_fraction, _) = profile.readout_profile(metadata)?;
                Ok(SensorReadout {
                    seconds,
                    direction,
                    sensor_fraction,
                })
            })();
            match resolved {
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
            last_capture_micros,
            gyro_adjust_micros,
            mode: config.stabilization,
            readout,
            report,
            warnings,
        };
        // Fail during preparation if any frame/readout lies outside telemetry,
        // rather than extrapolating or discovering a missing tail after export.
        let (start, end) = stabilizer.attitude.coverage();
        let half_readout = readout.map_or(0.0, |readout| readout.seconds * 500_000.0);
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
        // A repeated sample must describe the same sensor measurement. Never
        // average conflicting tails or infer an offset between camera clocks.
        for sample in samples.iter() {
            let absolute =
                origin
                    .checked_add(i64::try_from(sample.timestamp.as_micros()).map_err(|_| {
                        Error::InvalidMedia("gyro chapter timestamp overflow".into())
                    })?)
                    .ok_or_else(|| Error::InvalidMedia("gyro chapter timestamp overflow".into()))?;
            if absolute > previous_end {
                break;
            }
            let relative = absolute
                .checked_sub(self.camera_origin_micros)
                .and_then(|value| u64::try_from(value).ok())
                .map(Duration::from_micros)
                .ok_or_else(|| {
                    Error::InvalidMedia("chapter gyro overlap exceeds previous coverage".into())
                })?;
            let matched = self
                .samples
                .binary_search_by_key(&relative, |sample| sample.timestamp)
                .ok()
                .map(|index| &self.samples[index]);
            if matched.is_none_or(|old| {
                old.acceleration != sample.acceleration
                    || old.angular_velocity != sample.angular_velocity
            }) {
                return Err(Error::InvalidMedia(
                    "chapter gyro overlap contains conflicting or differently sampled measurements"
                        .into(),
                ));
            }
        }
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

fn synchronized_presentation(presentation: &[Vec<i64>]) -> bool {
    matches!(presentation, [a, b] if a == b)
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
    let mut run_start = 0;
    let mut previous = None;
    let mut selected = None;
    let mut overlapping_runs = 0;
    let timestamp = |row: &[u8]| i64::from_le_bytes(row[..8].try_into().unwrap());
    let max_gap = FusionOptions::default().max_sample_gap.as_micros() as u64;
    let mut finish = |start: usize, stop: usize| {
        let run = &bytes[start..stop];
        if let Some((lo, hi)) = interval {
            if run.len() >= 40 {
                let first = i128::from(timestamp(run));
                let last = i128::from(timestamp(&run[run.len() - 20..]));
                if first <= hi && last >= lo {
                    overlapping_runs += 1;
                    if first <= lo && last >= hi {
                        selected = Some(run);
                    }
                }
            }
        }
    };
    for (index, sample) in bytes.chunks_exact(20).enumerate() {
        let time = timestamp(sample);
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
            if interval.is_none() {
                return Err(error);
            }
            finish(run_start, boundary);
            run_start = boundary + 20;
            previous = None;
            continue;
        }
        if let Some(prior) = previous {
            if time <= prior || time.abs_diff(prior) > max_gap {
                if interval.is_none() {
                    return Err(Error::InvalidMedia(if time <= prior {
                        "raw gyro timestamps must be strictly increasing, including pre-roll".into()
                    } else {
                        "gyro timestamps exceed the permitted sample gap".into()
                    }));
                }
                finish(run_start, boundary);
                run_start = boundary;
            }
        }
        previous = Some(time);
    }
    if interval.is_none() {
        return Ok(bytes);
    }
    finish(run_start, bytes.len());
    if selected.is_some() && overlapping_runs > 1 {
        return Err(Error::InvalidMedia(
            "multiple gyro segments overlap the selected camera timestamps".into(),
        ));
    }
    selected.ok_or_else(|| {
        Error::InvalidMedia(
            "no continuous gyro coverage for the selected frame exposure interval".into(),
        )
    })
}

fn unique_record(records: &[RecordInfo], id: u8) -> Result<Option<&RecordInfo>> {
    let mut records = records.iter().filter(|record| record.id == id);
    let first = records.next();
    if records.next().is_some() {
        return Err(Error::InvalidMedia(format!(
            "duplicate telemetry record {id} is ambiguous"
        )));
    }
    Ok(first)
}

fn validate_timing_metadata(metadata: &InsvMetadata) -> Result<()> {
    if let Some(field) = metadata.unknown_fields.iter().find(|field| {
        matches!(
            field.number,
            24 | 25 | 28 | 29 | 30 | 59 | 62 | 64 | 65 | 133
        )
    }) {
        return Err(Error::InvalidMedia(format!(
            "stabilization timing metadata tag {} is malformed or unsupported",
            field.number
        )));
    }
    if metadata
        .timelapse_interval
        .is_some_and(|interval| interval != 0.0)
        || metadata
            .timelapse_interval_ms
            .is_some_and(|interval| interval != 0)
    {
        return Err(Error::MissingCapability(
            "stabilization of timelapse capture requires its explicit camera-time mapper".into(),
        ));
    }
    if metadata
        .rolling_shutter_time
        .is_some_and(|value| !value.is_finite() || value < 0.0)
    {
        return Err(Error::InvalidMedia(
            "rolling-shutter timing metadata is invalid".into(),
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
        assert!(!synchronized_presentation(&shifted));
        let mut shorter = times;
        shorter[1].pop();
        assert!(!synchronized_presentation(&shorter));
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
        let path = crate::recording_corpus::recording_path("x4");
        let mut reader = InsvReader::new(std::fs::File::open(path).unwrap()).unwrap();
        let inspection = reader.inspect().unwrap();
        let times = reader.video_presentation_timestamps().unwrap();
        let mut config = StitchConfig {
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
            Some((frame(85), frame(399))),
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

        config.rolling_shutter = RollingShutterCorrection::Required;
        let mut unqualified = inspection.clone();
        unqualified.metadata.firmware = Some("unqualified".into());
        let error = FileStabilizer::from_reader_in_range(
            &mut reader,
            &unqualified,
            &config,
            None,
            Some((frame(300), frame(339))),
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("X4 rolling-shutter"));
    }

    #[test]
    #[ignore = "real camera qualification"]
    fn lfs_x4_altered_track_matrix_omits_auto_and_rejects_required_readout() {
        use std::io::{SeekFrom, Write};

        let path = crate::recording_corpus::recording_path("x4");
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
        copy.seek(SeekFrom::Start(171_728_237)).unwrap();
        let mut word = [0; 4];
        copy.read_exact(&mut word).unwrap();
        assert_eq!(i32::from_be_bytes(word), 1 << 16);
        copy.seek(SeekFrom::Current(-4)).unwrap();
        copy.write_all(&(-65_536i32).to_be_bytes()).unwrap();
        copy.rewind().unwrap();
        let mut reader = InsvReader::new(copy).unwrap();
        let inspection = reader.inspect().unwrap();
        let start = Duration::from_millis(10_110);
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
    fn lfs_x4_readout_matches_held_out_image_rays_in_both_native_tracks() {
        verify_readout_vectors(
            "x4",
            include_bytes!("../../tests/fixtures/x4-readout-vectors.bin"),
            12,
            Some((84, 399)),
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
            assert!(
                score[1] < 0.97 && score[2] > 1.11 && score[3] > 1.20 && score[4] > 1.20,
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
        for tag in [24, 25, 28, 29, 62, 64, 65] {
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
