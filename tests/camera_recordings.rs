//! Run each real-camera contract for every entry in the Git LFS recording catalog.
#[cfg(feature = "media")]
#[path = "camera_recordings/accessory.rs"]
mod accessory;
#[cfg(feature = "media")]
#[path = "camera_recordings/media.rs"]
mod media;
#[cfg(feature = "media")]
#[path = "common/preview.rs"]
mod preview;
#[path = "common/recording_corpus.rs"]
mod recording_corpus;

use insta360_rs::{
    assets::sha256, calibration::OffsetSource, telemetry::decode_camera_exposure_record,
    CalibrationResolver, InputSet, InsvReader, OpticalConfig,
};
use recording_corpus::{for_each_recording, Recording};
use serde::Deserialize;
use serde_json::Value;
use std::fs::File;

#[cfg(feature = "media")]
#[derive(Deserialize)]
struct MetadataCapture {
    ordinal: usize,
    exposure_us: [i64; 2],
    record_ids: [u8; 2],
}

#[derive(Deserialize)]
struct Sdk {
    boxes: Vec<String>,
    first_frame_us: i64,
    codec_type: Option<String>,
    offset_versions: Vec<u8>,
    exposures: Vec<Exposure>,
    records: Vec<Record>,
    effective_optics: Value,
    canvas: [u32; 2],
    metashape_residuals_px: [[f64; 2]; 2],
    readout_ms: f64,
    #[cfg(feature = "media")]
    metadata_capture: MetadataCapture,
    capture_values: Value,
    profile_extension: Option<ProfileExtension>,
    #[serde(default)]
    intrinsics: Vec<[f64; 4]>,
    #[cfg(feature = "media")]
    trailer_sha256: String,
    #[cfg(feature = "media")]
    directory_sha256: String,
    #[cfg(feature = "media")]
    native_frames: Vec<NativeFrame>,
    #[cfg(feature = "media")]
    pixel_format: String,
    #[cfg(feature = "media")]
    color_range: String,
    #[cfg(feature = "media")]
    color_space: String,
    #[cfg(feature = "media")]
    color_primaries: String,
    #[cfg(feature = "media")]
    color_transfer: String,
    #[cfg(feature = "cli")]
    movie: Movie,
}

#[derive(Deserialize)]
struct ProfileExtension {
    sha256: String,
    groups: Vec<u32>,
    scalars: Vec<f64>,
}

#[derive(Deserialize)]
struct Exposure {
    id: u8,
    count: usize,
    first_us: i64,
    last_us: i64,
}
#[derive(Deserialize)]
struct Record {
    id: u8,
    #[cfg(feature = "media")]
    directory_slot: usize,
    offset: u64,
    format: u8,
    size: u64,
    sha256: String,
    #[cfg(feature = "media")]
    encoding: String,
    #[cfg(feature = "media")]
    decoded: Option<Value>,
    #[cfg(feature = "media")]
    jsonl: Option<Rows>,
    #[cfg(feature = "media")]
    images: Option<Images>,
}
#[cfg(feature = "media")]
#[derive(Deserialize)]
struct Rows {
    count: usize,
    first: Value,
    last: Value,
}
#[cfg(feature = "media")]
#[derive(Deserialize)]
struct Images {
    count: usize,
    width: usize,
    height: usize,
}
#[cfg(feature = "media")]
#[derive(Deserialize)]
struct NativeFrame {
    ordinal: u64,
    lens_sha256: [String; 2],
}
#[cfg(feature = "cli")]
#[derive(Deserialize)]
struct Movie {
    start_us: i64,
    duration_us: i64,
}
fn sdk(recording: &Recording) -> Sdk {
    serde_json::from_value(recording.sdk.clone()).expect("SDK fixture expectations")
}
fn assert_fields(actual: &Value, expected: &Value) {
    for (name, value) in expected.as_object().expect("expected named fields") {
        assert_eq!(actual.get(name), Some(value), "field {name}");
    }
}
fn videos(recording: &Recording) -> impl Iterator<Item = &recording_corpus::CorpusStream> {
    recording
        .streams
        .iter()
        .filter(|stream| stream.kind == "video")
}
#[cfg(feature = "media")]
fn micros(ordinal: u64, fps: [u32; 2]) -> u64 {
    ordinal * u64::from(fps[1]) * 1_000_000 / u64::from(fps[0])
}

#[test]
fn catalog_keeps_layout_and_media_qualification_distinct() {
    use std::collections::BTreeSet;

    let profiles = recording_corpus::recordings();
    let ids = profiles
        .iter()
        .map(|entry| entry.id.clone())
        .collect::<BTreeSet<_>>();
    assert_eq!(ids.len(), profiles.len());
    let expected = recording_corpus::layouts()
        .into_iter()
        .filter_map(|(id, layout)| {
            if layout.layout_only {
                return None;
            }
            // Full packet, movie and optical references describe one original.
            assert!(layout.chapters.len() == 1 && layout.chapters[0].len() == 1);
            Some(id)
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(ids, expected);
}

#[test]
#[ignore = "requires hydrated recording corpus"]
fn lfs_recording_layouts() {
    use insta360_rs::RecordingSequence;
    for (id, layout) in recording_corpus::layouts() {
        let paths = layout.paths(&id);
        let check_sequence = |sequence: RecordingSequence| {
            assert_eq!(sequence.complete, layout.complete, "{id}");
            assert_eq!(sequence.chapters.len(), paths.len(), "{id}");
            for (chapter, expected) in sequence.chapters.iter().zip(&paths) {
                assert_eq!(chapter.inputs.paths(), expected.as_slice(), "{id}");
            }
        };
        let mut identity = None;
        let mut inputs = Vec::new();
        for (files, chapter) in paths.iter().zip(&layout.chapters) {
            for (path, original) in files.iter().zip(chapter) {
                let mut reader = InsvReader::new(File::open(path).unwrap()).unwrap();
                let inspection = reader.inspect().unwrap();
                assert_eq!(
                    inspection.supports_realtime_clock(),
                    original.realtime_clock,
                    "{id}"
                );
                let metadata = inspection.metadata;
                assert!(!metadata.sequence_metadata_invalid, "{id}");
                assert_eq!(
                    serde_json::to_value(metadata.file_split_type).unwrap(),
                    serde_json::to_value(&original.split).unwrap(),
                    "{id}"
                );
                assert_eq!(
                    metadata.recording_group.is_some(),
                    original.group.is_some(),
                    "{id}"
                );
                if let (Some(actual), Some(expected)) = (metadata.recording_group, &original.group)
                {
                    assert_eq!(
                        (actual.capture_type, actual.index, actual.total),
                        (expected.capture_type, expected.index, expected.total),
                        "{id}"
                    );
                    assert_eq!(!actual.identity.is_empty(), expected.identified, "{id}");
                    if expected.identified {
                        let common = identity.get_or_insert_with(|| actual.identity.clone());
                        assert!(*common == actual.identity, "mismatched group in {id}");
                    }
                }
                if layout.discover {
                    check_sequence(RecordingSequence::discover(path).unwrap());
                }
            }
            inputs.push(InputSet::new(files.iter().rev().cloned().collect()).unwrap());
        }
        inputs.reverse();
        check_sequence(RecordingSequence::new(inputs).unwrap());
    }
}

#[test]
#[ignore = "requires hydrated recording corpus"]
fn lfs_recording_inventory() {
    for_each_recording(|recording| {
        let expectations = sdk(recording);
        let path = recording.path();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), recording.size);
        let info = insta360_rs::probe(&InputSet::discover(&path).unwrap()).unwrap();
        assert_eq!(
            info.camera_name.as_deref(),
            Some(recording.camera_name.as_str())
        );
        assert_eq!(
            serde_json::to_value(&info.camera).unwrap(),
            recording.camera
        );
        assert_eq!(info.camera.display_name(), recording.camera_display_name);
        assert_eq!(info.firmware.as_deref(), Some(recording.firmware.as_str()));
        assert_eq!(info.video_tracks.len(), videos(recording).count());
        for (track, expected) in info.video_tracks.iter().zip(videos(recording)) {
            assert_eq!(
                (track.width, track.height, track.codec.as_str()),
                (
                    recording.width,
                    recording.height,
                    expected.codec_tag.as_str()
                )
            );
        }
        assert!(
            (info.fps.unwrap() - f64::from(recording.fps[0]) / f64::from(recording.fps[1])).abs()
                < 1e-9
        );
        assert_eq!(
            (info.gyro_sample_count, info.exposure_sample_count),
            (recording.gyro_count, recording.exposure_count)
        );
        let mut reader = InsvReader::new(File::open(path).unwrap()).unwrap();
        let inspection = reader.inspect().unwrap();
        assert_eq!(
            inspection
                .boxes
                .iter()
                .map(|b| std::str::from_utf8(&b.kind).unwrap())
                .collect::<Vec<_>>(),
            expectations.boxes
        );
        assert_eq!(
            (
                inspection.trailer.offset,
                inspection.trailer.size,
                inspection.trailer.version
            ),
            (
                recording.trailer_offset,
                recording.size - recording.trailer_offset,
                3
            )
        );
        let records = &inspection.records;
        assert_eq!(records.len(), expectations.records.len());
        let metadata = &inspection.metadata;
        assert_eq!(
            serde_json::to_value(metadata.codec_type).unwrap(),
            serde_json::to_value(&expectations.codec_type).unwrap()
        );
        assert_eq!(
            metadata.first_frame_timestamp,
            Some(expectations.first_frame_us)
        );
        assert!(metadata.is_raw_gyro.unwrap());
        assert_eq!(metadata.rolling_shutter_time, Some(expectations.readout_ms));
        for expected in &expectations.records {
            let actual = records
                .iter()
                .find(|rec| rec.offset == expected.offset)
                .expect("expected record offset");
            assert_eq!(
                (actual.id, actual.format, actual.size),
                (expected.id, expected.format, expected.size)
            );
            let payload = reader.read_record_payload(actual, actual.size).unwrap();
            assert_eq!(
                sha256(&payload).to_hex(),
                expected.sha256,
                "record {}",
                actual.id
            );
        }
        for exposure in &expectations.exposures {
            let record = records
                .iter()
                .find(|entry| entry.id == exposure.id)
                .unwrap();
            let rows = decode_camera_exposure_record(
                &reader.read_record_payload(record, record.size).unwrap(),
                metadata,
            )
            .unwrap();
            assert_eq!(rows.len(), exposure.count);
            assert_eq!(rows.first().unwrap().timestamp_micros, exposure.first_us);
            assert_eq!(rows.last().unwrap().timestamp_micros, exposure.last_us);
        }
        let track_times = reader.video_presentation_timestamps().unwrap();
        assert_eq!(track_times.len(), videos(recording).count());
        for (track, expected) in track_times.iter().zip(videos(recording)) {
            assert_eq!(track.len() as u64, expected.packets);
            for (i, &pts) in track.iter().enumerate() {
                let numerator = i as i64 * i64::from(recording.fps[1]) * 1_000_000;
                assert_eq!(
                    pts,
                    (numerator + i64::from(recording.fps[0]) / 2) / i64::from(recording.fps[0])
                );
            }
        }
        assert_eq!(info.offset_versions, expectations.offset_versions);
        let detected = serde_json::to_value(info.optics.detected.unwrap()).unwrap();
        assert_fields(&detected, &expectations.effective_optics);
        assert_eq!(info.optics.encoded_lens_id, Some(recording.source_lens));
        let calibration = CalibrationResolver::default()
            .resolve_metadata(metadata, &OpticalConfig::default(), OffsetSource::Current)
            .unwrap();
        assert_eq!(
            calibration.offset_version,
            *expectations.offset_versions.last().unwrap()
        );
        assert_eq!(
            calibration.lenses.each_ref().map(|lens| lens.lens_type),
            [recording.target_lens; 2]
        );
        assert_eq!(
            [calibration.canvas_width, calibration.canvas_height],
            expectations.canvas
        );
        if !expectations.intrinsics.is_empty() {
            assert_eq!(expectations.intrinsics.len(), calibration.lenses.len());
            for (lens, &[f, cx, cy, xi]) in calibration.lenses.iter().zip(&expectations.intrinsics)
            {
                for (actual, want) in [
                    (lens.fx, f),
                    (lens.fy, f),
                    (lens.cx, cx),
                    (lens.cy, cy),
                    (lens.xi.unwrap(), xi),
                ] {
                    assert!((actual - want).abs() < 1e-6, "{actual} vs {want}");
                }
            }
        }
        // Independent Metashape projections at native output dimensions, in A/B order.
        for (index, [rms, maximum]) in expectations.metashape_residuals_px.into_iter().enumerate() {
            let fit = insta360_rs::calibration::metashape::fit_metashape(
                &calibration,
                index,
                recording.width,
                recording.height,
            )
            .unwrap();
            assert!((fit.rms_px - rms).abs() < 1e-4, "lens {index}: {fit:?}");
            assert!((fit.max_px - maximum).abs() < 1e-4, "lens {index}: {fit:?}");
            assert_eq!(fit.validation_boundary_samples, 48);
            assert!(fit.validation_sector_samples.iter().all(|&n| n > 0));
            let strict = rms <= 0.25 && maximum <= 1.0;
            assert_eq!(fit.xml.is_some(), strict);
            assert_eq!(fit.initialization.requires_refinement, !strict);
            assert!(fit.initialization.xml.is_some());
        }
        if let Some(extension) = &expectations.profile_extension {
            assert_eq!(metadata.profile_extensions.len(), 1);
            assert_eq!(
                sha256(&metadata.profile_extensions[0]).to_hex(),
                extension.sha256
            );
            let profiles: Vec<_> = metadata.profile_entries().collect();
            assert_eq!(
                profiles.iter().map(|entry| entry.group).collect::<Vec<_>>(),
                extension.groups
            );
            assert_eq!(
                profiles
                    .iter()
                    .filter_map(|entry| entry.scalar)
                    .collect::<Vec<_>>(),
                extension.scalars
            );
        }
        let mut capture = serde_json::Map::new();
        for entry in metadata.capture_details() {
            capture.extend(
                serde_json::to_value(entry)
                    .unwrap()
                    .as_object()
                    .unwrap()
                    .clone(),
            );
        }
        assert_fields(&Value::Object(capture), &expectations.capture_values);
    });
}

#[cfg(feature = "media")]
#[test]
#[ignore = "requires hydrated recording corpus"]
fn lfs_recording_metadata_observations() {
    use insta360_rs::{media::ChapterMotionMetadata, ReadoutDirection, RecordingSequence};
    for_each_recording(|recording| {
        let expected = sdk(recording);
        let reference = &expected.metadata_capture;
        let ordinal = reference.ordinal;
        let sequence =
            RecordingSequence::single(InputSet::discover(recording.path()).unwrap()).unwrap();
        let mut reader = InsvReader::new(File::open(recording.path()).unwrap()).unwrap();
        let presentation = reader.video_presentation_timestamps().unwrap();
        let chapter = ChapterMotionMetadata::open(&sequence.chapters[0], None).unwrap();
        if recording.motion == "global_only" {
            assert!(chapter.readout().is_none());
        } else {
            let (direction, seconds) = chapter.readout().expect("native capture readout");
            assert_eq!(direction, ReadoutDirection::TopToBottom);
            assert!((seconds * 1000.0 - expected.readout_ms).abs() < 1e-8);
        }
        assert!(chapter.source_coverage_complete());

        for (i, track) in presentation.iter().enumerate() {
            let pts = track[ordinal];
            let timing = chapter.capture_timing(i, pts).unwrap();
            assert_eq!(timing.exposure_input_index, 0);
            assert_eq!(timing.exposure_record_id, reference.record_ids[i]);
            assert_eq!(
                timing.shared_primary_exposure,
                reference.record_ids == [4, 4]
            );
            assert_eq!(chapter.readout_for_lens(i), chapter.readout());
            assert_eq!(
                timing.exposure_timestamp_us,
                reference.exposure_us[i].to_string()
            );
            let observation = chapter.observation(i, pts).unwrap();
            assert_eq!(observation.imu_query_time_us, timing.imu_query_time_us);
            let id = timing.imu_segment_id.unwrap();
            let (_, samples) = chapter
                .source_sample_runs()
                .find(|(k, _)| *k == id)
                .unwrap();
            let relative =
                timing.imu_query_time_us.parse::<i64>().unwrap() - chapter.camera_origin_micros();
            let t = std::time::Duration::from_micros(relative.try_into().unwrap());
            assert!(samples[0].timestamp <= t && t <= samples.last().unwrap().timestamp);
        }
        // An unreadable gyro declaration must not hide either lens's recorded exposure.
        let mut invalid_gyro = sequence.chapters[0].clone();
        invalid_gyro
            .inspection
            .records
            .iter_mut()
            .find(|r| r.id == 3)
            .unwrap()
            .format = 255;
        let exposure_only = ChapterMotionMetadata::open(&invalid_gyro, None).unwrap();
        assert!(exposure_only.source_error().unwrap().contains("format"));
        for (lens, track) in presentation.iter().enumerate() {
            let timing = exposure_only.capture_timing(lens, track[ordinal]).unwrap();
            assert_eq!(
                timing.exposure_timestamp_us,
                reference.exposure_us[lens].to_string()
            );
            assert!(timing.imu_segment_id.is_none());
        }
    });
}

#[cfg(feature = "media")]
#[test]
#[ignore = "requires hydrated recording corpus"]
fn lfs_packet_archive_and_native_lens_pairs() {
    for_each_recording(|recording| {
        let expectations = sdk(recording);
        media::archive(recording, &expectations);
        media::native_pairs(recording, &expectations);
    });
}

#[cfg(feature = "cli")]
#[path = "camera_recordings/cli.rs"]
mod cli;
