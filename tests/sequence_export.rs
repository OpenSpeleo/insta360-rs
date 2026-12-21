#![cfg(feature = "media")]

#[allow(dead_code)]
mod common;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use ffmpeg::util::mathematics::rescale::Rescale;
use ffmpeg_next as ffmpeg;
use insta360_rs::media::{ExportEvent, Exporter};
use insta360_rs::{
    AudioPolicy, Environment, EquirectangularProjection, Housing, InputSet, MediaAcceleration,
    OpticalConfig, ProcessingBackend, RecordingSequence, RollingShutterCorrection, Stabilization,
    StitchConfig, VideoExportOptions,
};

fn varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 128 {
        out.push(value as u8 | 128);
        value >>= 7;
    }
    out.push(value as u8);
}
fn integer(out: &mut Vec<u8>, tag: u32, value: u64) {
    varint(out, u64::from(tag) * 8);
    varint(out, value);
}
fn bytes(out: &mut Vec<u8>, tag: u32, value: &[u8]) {
    varint(out, u64::from(tag) * 8 + 2);
    varint(out, value.len() as u64);
    out.extend(value);
}
fn tail(index: u32, total: u32) -> Vec<u8> {
    tail_with_stream_type(index, total, 3)
}

fn tail_with_stream_type(index: u32, total: u32, stream_type: u64) -> Vec<u8> {
    tail_with_motion(index, total, stream_type, false)
}

fn tail_with_motion(index: u32, total: u32, stream_type: u64, motion: bool) -> Vec<u8> {
    let mut data = Vec::new();
    bytes(&mut data, 1, b"SEQUENCE-EXPORT-TEST");
    bytes(&mut data, 2, b"Insta360 X5");
    bytes(
        &mut data,
        111,
        common::x5_v6_underwater_calibration(64, 64)
            .raw_offset
            .as_bytes(),
    );
    if stream_type != 0 {
        integer(&mut data, 80, 2);
    }
    integer(&mut data, 131, stream_type);
    integer(&mut data, 88, if total == 1 { 1 } else { 2 });
    let mut group = Vec::new();
    integer(&mut group, 1, 20);
    integer(&mut group, 2, index.into());
    bytes(&mut group, 3, b"synthetic-export-group");
    integer(&mut group, 4, total.into());
    bytes(&mut data, 26, &group);
    let mut motion_records = Vec::new();
    if motion {
        integer(&mut data, 24, 1_100_000 + u64::from(index) * 500_000);
        integer(&mut data, 62, 1); // compact raw IMU samples
        integer(&mut data, 64, 1); // native video PTS + first-frame camera timestamp
        integer(&mut data, 29, 0); // explicitly no gyro adjustment
        let mut range = Vec::new();
        integer(&mut range, 1, 32);
        integer(&mut range, 2, 2000);
        bytes(&mut data, 65, &range);
        let mut gyro = Vec::new();
        for sample in 0_i64..=1200 {
            gyro.extend_from_slice(&(1_000_000 + sample * 1000).to_le_bytes());
            for value in [1024, 0, 0, 1000, 0, 0] {
                gyro.extend_from_slice(&((32768 + value) as u16).to_le_bytes());
            }
        }
        let mut exposure = Vec::new();
        for sample in 0_i64..=12 {
            exposure.extend_from_slice(&(1_000_000 + sample * 100_000).to_le_bytes());
            exposure.extend_from_slice(&0.01_f64.to_le_bytes());
        }
        motion_records.push((3, 0, gyro));
        motion_records.push((4, 0, exposure));
    }
    let mut records = vec![(1, 1, data)];
    records.extend(motion_records);
    let mut payload = Vec::new();
    let mut directory = vec![0u8; 10];
    for (id, format, record) in records {
        directory.extend([id, format]);
        directory.extend((record.len() as u32).to_le_bytes());
        directory.extend((payload.len() as u32).to_le_bytes());
        payload.extend(&record);
        payload.extend([format, id]);
        payload.extend((record.len() as u32).to_le_bytes());
    }
    payload.extend(&directory);
    payload.extend([0, 0]);
    payload.extend((directory.len() as u32).to_le_bytes());
    payload.extend([0u8; 32]);
    payload.extend(((payload.len() + 40) as u32).to_le_bytes());
    payload.extend(3u32.to_le_bytes());
    payload.extend(b"8db42d694ccc418790edff439fe026bf");
    let mut result = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
    result.extend(b"inst");
    result.extend(payload);
    result
}

fn source(directory: &Path, index: u32, total: u32, audio: bool) -> PathBuf {
    source_with_group(directory, index, total, audio, (index, total))
}

fn source_with_group(
    directory: &Path,
    index: u32,
    total: u32,
    audio: bool,
    group: (u32, u32),
) -> PathBuf {
    let path = directory.join(format!("source_{total}_{index}.insv"));
    let start = if total == 1 { 0 } else { index * 5 };
    let end = if total == 1 { 10 } else { start + 5 };
    let filters = format!("[0:v]trim=start_frame={start}:end_frame={end},setpts=PTS-STARTPTS[a];[1:v]trim=start_frame={start}:end_frame={end},setpts=PTS-STARTPTS[b]");
    let mut command = Command::new("ffmpeg");
    command.args([
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=64x64:rate=10:duration=1",
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=64x64:rate=10:duration=1",
    ]);
    if audio {
        command.args([
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=500:sample_rate=48000:duration=1",
        ]);
    }
    command.args(["-filter_complex", &filters, "-map", "[a]", "-map", "[b]"]);
    if audio {
        // A shared output -t can stall FFmpeg with two videos and delayed audio.
        // At 48 kHz and 10 fps, subtract the 50 ms offset and keep the complete
        // AAC frame that straddles the video end for the packet clipping tests.
        let samples = ((end - start) * 4_800 - 2_400).next_multiple_of(1_024);
        command.args([
            "-map",
            "2:a",
            "-af",
            &format!("asetpts=PTS+0.05/TB,atrim=end_sample={samples}"),
            "-c:a",
            "aac",
        ]);
    }
    command
        .args([
            "-c:v",
            "mpeg4",
            "-g",
            "1",
            "-q:v",
            "2",
            "-pix_fmt",
            "yuv420p",
            "-threads",
            "1",
            "-movie_timescale",
            "1000000",
            "-f",
            "mp4",
        ])
        .arg(&path);
    let output = command.output().expect("ffmpeg fixture prerequisite");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(&tail(group.0, group.1))
        .unwrap();
    path
}

fn exporter(sequence: RecordingSequence) -> Exporter {
    Exporter::from_sequence(sequence, cpu_config()).unwrap()
}

fn cpu_config() -> StitchConfig {
    StitchConfig {
        optics: OpticalConfig {
            housing: Housing::InvisibleDiveCase,
            environment: Environment::Underwater,
            ..OpticalConfig::default()
        },
        stabilization: Stabilization::Off,
        rolling_shutter: RollingShutterCorrection::Off,
        backend: ProcessingBackend::Cpu,
        projection: Some(EquirectangularProjection {
            width: 128,
            height: 64,
        }),
        ..StitchConfig::default()
    }
}

fn options(audio: AudioPolicy) -> VideoExportOptions {
    VideoExportOptions {
        audio,
        acceleration: MediaAcceleration::Software,
        ..VideoExportOptions::default()
    }
}

fn motion_source(directory: &Path, index: u32, total: u32) -> InputSet {
    use std::io::{Seek, SeekFrom};
    let path = source(directory, index, total, false);
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let offset = file.metadata().unwrap().len() - tail(index, total).len() as u64;
    file.set_len(offset).unwrap();
    file.seek(SeekFrom::Start(offset)).unwrap();
    file.write_all(&tail_with_motion(index, total, 3, true))
        .unwrap();
    InputSet::discover(path).unwrap()
}

#[test]
fn sparse_requests_fall_back_to_sequential_pairs_without_a_usable_index() {
    use insta360_rs::{FrameSelection, ImageExportOptions, InsvReader};
    let directory = tempfile::tempdir().unwrap();
    let source = source(directory.path(), 0, 1, false);
    let render = |path: &Path, selection| {
        let sequence = RecordingSequence::single(InputSet::discover(path).unwrap()).unwrap();
        let output = tempfile::tempdir().unwrap();
        let report = exporter(sequence)
            .export_frames(output.path(), selection, ImageExportOptions::default())
            .wait()
            .unwrap();
        report
            .outputs
            .iter()
            .map(|file| fs::read(file).unwrap())
            .collect::<Vec<_>>()
    };
    let indices = || FrameSelection::Indices(vec![0, 3, 9]);
    let times = || {
        FrameSelection::Timestamps(vec![
            Duration::ZERO,
            Duration::from_millis(299),
            Duration::from_millis(900),
        ])
    };
    let expected = render(&source, indices());
    assert_eq!(expected.len(), 3);
    assert_ne!(expected[0], expected[2]);
    assert_eq!(render(&source, times()), expected);

    // FFmpeg can demux the same frame durations when the SDK's bounded
    // index cannot interpret the stts header version or reserved flags.
    let bytes = fs::read(source).unwrap();
    let offset = bytes.windows(8).position(|w| w == b"stts\0\0\0\0").unwrap() + 4;
    for index in [0, 3] {
        let path = directory.path().join(format!("timing-{index}.insv"));
        let mut copy = bytes.clone();
        copy[offset + index] = 1;
        fs::write(&path, copy).unwrap();
        let mut reader = InsvReader::new(fs::File::open(&path).unwrap()).unwrap();
        assert!(reader.video_presentation_timestamps().is_err());
        assert_eq!(render(&path, indices()), expected);
        assert_eq!(render(&path, times()), expected);
    }
}

#[test]
fn motion_follows_source_axes_across_camera_families_and_unknown_names() {
    use insta360_rs::media::{inspect_motion_support, inspect_motion_support_in_range};
    use std::sync::atomic::AtomicBool;
    let directory = tempfile::tempdir().unwrap();
    let mut sequence = RecordingSequence::single(motion_source(directory.path(), 0, 1)).unwrap();
    let cancel = AtomicBool::new(false);
    let baseline = inspect_motion_support(&sequence, &cancel).unwrap();
    assert_eq!(baseline.stabilization_error, None);
    let original = &sequence.chapters[0].inspection.metadata.offsets[0];
    let fields: Vec<_> = original.value.split('_').map(str::to_owned).collect();
    assert_eq!((original.version, fields.len()), (6, 56));
    for (name, lens) in [
        ("Insta360 X4 Air", "131"),
        ("B2", "142"),
        ("Insta360 X3", "71"),
        ("Insta360 X4", "71"),
        ("Insta360 X6", "193"),
        ("New panorama camera", "113"),
        ("New panorama camera", "999"),
    ] {
        for version in [0, 1, 2, 4] {
            let mut offset = fields.clone();
            offset[27] = lens.into();
            offset[54] = lens.into();
            offset[55] = ((6_u32 << 16) | (version << 8)).to_string();
            let metadata = &mut sequence.chapters[0].inspection.metadata;
            metadata.camera_name = Some(name.into());
            metadata.offsets[0].value = offset.join("_");
            metadata.rolling_shutter_time = Some(10.0);
            metadata.crop_window = Some(insta360_rs::container::CropWindow {
                source_width: 64,
                source_height: 64,
                destination_width: 64,
                destination_height: 64,
                x_offset: 0,
                y_offset: 0,
                unknown_fields: Vec::new(),
            });
            assert!(sequence.supports_scoped_motion());
            let point = Duration::from_millis(200);
            for support in [
                inspect_motion_support(&sequence, &cancel).unwrap(),
                inspect_motion_support_in_range(&sequence, &cancel, point, point).unwrap(),
            ] {
                if version == 2 {
                    assert!(support
                        .stabilization_error
                        .unwrap()
                        .contains("gyro axis mapping"));
                    assert!(support.rolling_shutter_error.is_some());
                    assert!(support.automatic_readout_error.is_some());
                } else {
                    assert_eq!(
                        support.stabilization_error, None,
                        "{name} / {lens} / {version}"
                    );
                    assert_eq!(support.rolling_shutter_error, None);
                    assert_eq!(support.automatic_readout_error, None);
                    assert_eq!(
                        support.available_modes().collect::<Vec<_>>(),
                        [
                            Stabilization::Off,
                            Stabilization::DirectionLock,
                            Stabilization::FlowState
                        ]
                    );
                }
            }
        }
    }
}

#[test]
fn source_motion_support_is_independent_of_rendering_and_preserves_readout_failures() {
    use insta360_rs::container::{CropWindow, FileRotation};
    use insta360_rs::media::inspect_motion_support;
    use std::sync::atomic::AtomicBool;
    let directory = tempfile::tempdir().unwrap();
    let mut sequence = RecordingSequence::new(vec![
        motion_source(directory.path(), 0, 2),
        motion_source(directory.path(), 1, 2),
    ])
    .unwrap();
    for chapter in &mut sequence.chapters {
        let metadata = &mut chapter.inspection.metadata;
        // Motion reads the source lens before resolving the output optics.
        metadata.offset_state = Some(insta360_rs::container::OffsetState::Other(999));
        metadata.recorded_color_mode_invalid = true; // color must never be resolved
        metadata.file_rotation = Some(FileRotation::Degrees0);
        metadata.rolling_shutter_time = Some(10.0);
        metadata.crop_window = Some(CropWindow {
            source_width: 64,
            source_height: 64,
            destination_width: 64,
            destination_height: 64,
            x_offset: 0,
            y_offset: 0,
            unknown_fields: vec![],
        });
    }
    let cancel = AtomicBool::new(false);
    let supported = inspect_motion_support(&sequence, &cancel).unwrap();
    assert_eq!(supported.stabilization_error, None);
    assert_eq!(supported.rolling_shutter_error, None);
    assert!(matches!(
        inspect_motion_support(&sequence, &AtomicBool::new(true)),
        Err(insta360_rs::Error::Cancelled)
    ));
    assert_eq!(
        inspect_motion_support(&sequence, &cancel).unwrap(),
        supported
    );
    let mut unavailable = sequence.clone();
    unavailable.chapters[1].inspection.metadata.offsets.clear();
    let report = inspect_motion_support(&unavailable, &cancel).unwrap();
    assert!(report
        .stabilization_error
        .unwrap()
        .contains("missing current source offset"));
    assert!(report.rolling_shutter_error.is_some());
    unavailable = sequence.clone();
    unavailable.chapters[1].inspection.metadata.crop_window = None;
    let report = inspect_motion_support(&unavailable, &cancel).unwrap();
    assert_eq!(report.stabilization_error, None);
    assert!(report
        .rolling_shutter_error
        .unwrap()
        .contains("crop metadata is missing"));
    unavailable = sequence.clone();
    unavailable.chapters[1]
        .inspection
        .metadata
        .rolling_shutter_time = Some(10_000.0);
    let report = inspect_motion_support(&unavailable, &cancel).unwrap();
    assert_eq!(report.stabilization_error, None);
    assert!(report
        .rolling_shutter_error
        .unwrap()
        .contains("readout duration exceeds"));
    unavailable.chapters[1]
        .inspection
        .metadata
        .rolling_shutter_time = Some(-1.0);
    let report = inspect_motion_support(&unavailable, &cancel).unwrap();
    // Field 25 belongs to readout. A bad duration must fail both readout
    // policies without discarding an otherwise valid multi-chapter clock.
    assert_eq!(report.stabilization_error, None);
    for error in [report.rolling_shutter_error, report.automatic_readout_error] {
        assert!(error
            .unwrap()
            .contains("malformed rolling-shutter duration (tag 25)"));
    }
    unavailable = sequence.clone();
    unavailable.chapters[1]
        .inspection
        .metadata
        .first_frame_timestamp = sequence.chapters[0]
        .inspection
        .metadata
        .first_frame_timestamp;
    let report = inspect_motion_support(&unavailable, &cancel).unwrap();
    for error in [report.stabilization_error, report.rolling_shutter_error] {
        assert!(error
            .unwrap()
            .contains("chapter capture clock repeats or moves backwards"));
    }
    unavailable = sequence;
    unavailable.chapters[0].inspection.metadata.camera_name = Some("Insta360 X3".into());
    let report = inspect_motion_support(&unavailable, &cancel).unwrap();
    assert!(report.stabilization_error.is_some());
    assert!(report.rolling_shutter_error.is_some());
}

#[test]
fn motion_preflight_rejects_empty_ranges_but_allows_the_next_chapter() {
    use insta360_rs::media::{inspect_motion_support_for, MotionSelection};
    let directory = tempfile::tempdir().unwrap();
    let full = RecordingSequence::single(motion_source(directory.path(), 0, 1)).unwrap();
    let split = RecordingSequence::new(vec![
        motion_source(directory.path(), 0, 2),
        motion_source(directory.path(), 1, 2),
    ])
    .unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    for sequence in [&full, &split] {
        for (start, end, valid) in [
            (450, 450, true), // point advances to frame 5, across a chapter boundary
            (450, 475, false),
            (450, 500, true),
            (501, 599, false),
            (950, 950, false), // inside the duration, after the final sample
        ] {
            let range = MotionSelection::Inclusive {
                start: Duration::from_millis(start),
                end: Duration::from_millis(end),
            };
            let report = inspect_motion_support_for(sequence, &cancel, range).unwrap();
            assert_eq!(report.stabilization_error.is_none(), valid, "{range:?}");
        }
        let range = MotionSelection::Trim {
            start: Duration::from_millis(450),
            end: Duration::from_millis(500),
        };
        let report = inspect_motion_support_for(sequence, &cancel, range).unwrap();
        assert!(report
            .stabilization_error
            .unwrap()
            .contains("no source frames"));
    }
}

#[test]
fn unstabilized_preflight_and_export_agree_on_empty_fractional_trims() {
    let directory = tempfile::tempdir().unwrap();
    let chapter =
        |index, total| InputSet::discover(source(directory.path(), index, total, false)).unwrap();
    let full = RecordingSequence::single(chapter(0, 1)).unwrap();
    let split = RecordingSequence::new(vec![chapter(0, 2), chapter(1, 2)]).unwrap();
    for source in [full, split] {
        let export = exporter(source);
        let path = directory.path().join("empty.mp4");
        let mut trim = VideoExportOptions {
            start: Some(Duration::from_millis(450)),
            duration: Some(Duration::from_millis(50)),
            ..options(AudioPolicy::Drop)
        };
        // At 10 fps, the next pair belongs to the excluded upper boundary.
        let error = export.export_video(&path, trim.clone()).wait().unwrap_err();
        assert!(error.to_string().contains("no decodable frames"), "{error}");
        assert!(!path.exists());
        let error = export.preflight_video(&trim).unwrap_err();
        assert!(error.to_string().contains("no source frames"), "{error}");
        trim.duration = Some(Duration::from_nanos(50_000_001));
        export.preflight_video(&trim).unwrap();
    }
}

#[test]
fn exact_stills_replay_chapter_motion_on_late_backward_and_repeated_requests() {
    check_exact_replay(insta360_rs::UnderwaterColorMode::Off);
    #[cfg(feature = "underwater-ai")]
    check_exact_replay(insta360_rs::UnderwaterColorMode::Ai);
}

fn check_exact_replay(mode: insta360_rs::UnderwaterColorMode) {
    use insta360_rs::media::RecordingFrameRenderer;
    use std::sync::atomic::AtomicBool;
    let directory = tempfile::tempdir().unwrap();
    let full = RecordingSequence::single(motion_source(directory.path(), 0, 1)).unwrap();
    let split = RecordingSequence::new(vec![
        motion_source(directory.path(), 0, 2),
        motion_source(directory.path(), 1, 2),
    ])
    .unwrap();
    let settings = StitchConfig {
        optics: OpticalConfig {
            housing: Housing::InvisibleDiveCase,
            environment: Environment::Underwater,
            ..OpticalConfig::default()
        },
        stabilization: Stabilization::DirectionLock,
        rolling_shutter: RollingShutterCorrection::Off,
        backend: ProcessingBackend::Cpu,
        underwater_color: insta360_rs::UnderwaterColorOptions {
            mode,
            ..Default::default()
        },
        ..StitchConfig::default()
    };
    let projection = EquirectangularProjection {
        width: 128,
        height: 64,
    };
    let cancel = AtomicBool::new(false);
    let collect = |sequence: &RecordingSequence| {
        let mut reader = insta360_rs::PairedReader::open(sequence, Duration::ZERO).unwrap();
        let mut pairs = Vec::new();
        while let Some(pair) = reader.next_pair(&cancel).unwrap() {
            pairs.push(pair);
        }
        pairs
    };
    let full_pairs = collect(&full);
    let split_pairs = collect(&split);
    assert_eq!(full_pairs.len(), 10);
    assert_eq!(split_pairs.len(), 10);
    let mut reference = RecordingFrameRenderer::new(full, settings.clone()).unwrap();
    let expected: Vec<_> = full_pairs
        .iter()
        .map(|pair| {
            reference
                .render_strict(pair, projection, &cancel)
                .unwrap()
                .frame
        })
        .collect();
    let mut renderer = RecordingFrameRenderer::new(split, settings).unwrap();
    let reports = renderer.prepare_all(Some(projection), &cancel).unwrap();
    assert_eq!(reports.len(), 2);
    assert_eq!(
        renderer.prepare_all(Some(projection), &cancel).unwrap(),
        reports
    );
    let mut invalid = split_pairs[7].identity();
    invalid.a_pts += 1;
    invalid.b_pts += 1;
    renderer.set_motion_frame(invalid).unwrap();
    assert!(renderer.prepare_all(Some(projection), &cancel).is_err());
    for index in [7, 2, 9, 0, 5, 4, 7, 7] {
        renderer
            .set_motion_frame(split_pairs[index].identity())
            .unwrap();
        let actual = renderer
            .render_strict(&split_pairs[index], projection, &cancel)
            .unwrap();
        assert_eq!(
            actual.frame.as_rgb8(),
            expected[index].as_rgb8(),
            "{mode:?} frame {index}"
        );
    }
    assert_ne!(
        expected[0].as_rgb8(),
        expected[7].as_rgb8(),
        "fixture must vary over time"
    );
}

fn run(exporter: &Exporter, path: &Path, options: VideoExportOptions) -> (u64, Vec<ExportEvent>) {
    let job = exporter.export_video(path, options);
    let mut events = Vec::new();
    while !job.is_finished() {
        if let Some(event) = job.recv_event_timeout(Duration::from_millis(100)) {
            events.push(event);
        }
    }
    while let Some(event) = job.try_event() {
        events.push(event);
    }
    (job.wait().expect("stitched export").frames_written, events)
}

fn decoded(path: &Path) -> Vec<u8> {
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args([
            "-map", "0:v:0", "-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

#[cfg(feature = "ai-stitching")]
#[test]
fn enhancements_reach_encoded_video_without_delaying_or_dropping_frames() {
    let directory = tempfile::tempdir().unwrap();
    let path = source(directory.path(), 0, 1, false);
    let sequence = RecordingSequence::single(InputSet::discover(path).unwrap()).unwrap();
    let render = |name: &str, config: StitchConfig| {
        let exporter = Exporter::from_sequence(sequence.clone(), config).unwrap();
        let output = directory.path().join(name);
        let clip = VideoExportOptions {
            duration: Some(Duration::from_millis(300)),
            ..options(AudioPolicy::Drop)
        };
        assert_eq!(run(&exporter, &output, clip).0, 3);
        let rgb = decoded(&output);
        assert_eq!(rgb.len(), 3 * 128 * 64 * 3);
        rgb
    };
    let original = render("original.mp4", cpu_config());
    let enhanced = render(
        "enhanced.mp4",
        StitchConfig {
            color_plus: true,
            deflicker: true,
            ..cpu_config()
        },
    );
    assert!(original != enhanced);
}

fn damage_video_packet(path: &Path, frame: usize) {
    use std::io::{Seek, SeekFrom};

    ffmpeg::init().unwrap();
    let packet = ffmpeg::format::input(path)
        .unwrap()
        .packets()
        .filter(|(stream, _)| stream.index() == 0)
        .nth(frame)
        .unwrap()
        .1;
    let mut file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.seek(SeekFrom::Start(packet.position().try_into().unwrap()))
        .unwrap();
    file.write_all(&vec![0; packet.size()]).unwrap();
}

fn verify_trim_before_damage(sequence: RecordingSequence, directory: &Path, audio: &Path) {
    let exporter = exporter(sequence);
    let full = directory.join("damaged.mp4");
    assert!(exporter
        .export_video(&full, options(AudioPolicy::Copy))
        .wait()
        .is_err());
    assert!(!full.exists());
    let clipped = directory.join("clean.mp4");
    let trim = VideoExportOptions {
        duration: Some(Duration::from_millis(500)),
        ..options(AudioPolicy::Copy)
    };
    exporter.preflight_video(&trim).unwrap();
    assert_eq!(run(&exporter, &clipped, trim).0, 5);
    let expected = audio_packets(audio)
        .into_iter()
        .filter(|(_, end, _)| *end <= 500_000)
        .map(|(pts, _, bytes)| (pts, bytes))
        .collect::<Vec<_>>();
    let actual = audio_packets(&clipped)
        .into_iter()
        .map(|(pts, _, bytes)| (pts, bytes))
        .collect::<Vec<_>>();
    assert!(!expected.is_empty());
    assert_audio_matches(&actual, &expected);
}

#[test]
fn trim_does_not_decode_damaged_video_in_an_excluded_chapter() {
    let directory = tempfile::tempdir().unwrap();
    let a = source(directory.path(), 0, 2, true);
    let b = source(directory.path(), 1, 2, true);
    damage_video_packet(&b, 0);
    let sequence = RecordingSequence::new(vec![
        InputSet::discover(&a).unwrap(),
        InputSet::discover(&b).unwrap(),
    ])
    .unwrap();
    verify_trim_before_damage(sequence, directory.path(), &a);
}

#[test]
fn trim_does_not_decode_damaged_video_in_the_first_excluded_pair() {
    let directory = tempfile::tempdir().unwrap();
    let a = source(directory.path(), 0, 1, true);
    damage_video_packet(&a, 5);
    let sequence = RecordingSequence::single(InputSet::discover(&a).unwrap()).unwrap();
    verify_trim_before_damage(sequence, directory.path(), &a);
}

#[test]
fn chapter_boundary_matches_unsplit_frames_with_one_encoder_and_global_clipping() {
    let directory = tempfile::tempdir().unwrap();
    let full = source(directory.path(), 0, 1, false);
    let a = source(directory.path(), 0, 2, false);
    let b = source(directory.path(), 1, 2, false);
    let full = exporter(RecordingSequence::single(InputSet::discover(full).unwrap()).unwrap());
    let sequence = exporter(
        RecordingSequence::new(vec![
            InputSet::discover(a).unwrap(),
            InputSet::discover(b).unwrap(),
        ])
        .unwrap(),
    );
    let whole_path = directory.path().join("whole.mp4");
    let split_path = directory.path().join("split.mp4");
    assert_eq!(run(&full, &whole_path, options(AudioPolicy::Drop)).0, 10);
    let (frames, events) = run(&sequence, &split_path, options(AudioPolicy::Drop));
    assert_eq!(frames, 10);
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, ExportEvent::EncoderSelected(_)))
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, ExportEvent::BackendSelected(_)))
            .count(),
        1
    );
    assert!(events.iter().any(|event| matches!(event, ExportEvent::EncoderSelected(report) if !report.hardware && report.audio_tracks == 0)));
    assert_eq!(decoded(&whole_path), decoded(&split_path));
    let clip = VideoExportOptions {
        start: Some(Duration::from_millis(300)),
        duration: Some(Duration::from_millis(400)),
        ..options(AudioPolicy::Drop)
    };
    let report = sequence.preflight_video(&clip).unwrap();
    assert_eq!(report.chapter_count, 2);
    assert_eq!(report.duration, Duration::from_millis(400));
    let clip_path = directory.path().join("clip.mp4");
    assert_eq!(run(&sequence, &clip_path, clip).0, 4);
}

#[test]
fn sparse_member_indices_and_submedia_totals_export_available_chapters_continuously() {
    let directory = tempfile::tempdir().unwrap();
    let full = source(directory.path(), 0, 1, false);
    let full = exporter(RecordingSequence::single(InputSet::discover(full).unwrap()).unwrap());
    let whole_path = directory.path().join("whole.mp4");
    assert_eq!(run(&full, &whole_path, options(AudioPolicy::Drop)).0, 10);
    let expected = decoded(&whole_path);

    for (origin, total) in [(0, 0), (37, 4)] {
        let source_directory = directory.path().join(format!("total-{total}"));
        fs::create_dir(&source_directory).unwrap();
        let first = source_with_group(&source_directory, 0, 2, false, (origin, total));
        let second = source_with_group(&source_directory, 1, 2, false, (origin + 2, total));
        let sequence = RecordingSequence::new(vec![
            InputSet::discover(second).unwrap(),
            InputSet::discover(&first).unwrap(),
        ])
        .unwrap();
        assert!(!sequence.complete);
        assert!(sequence.warnings.is_empty());
        let export = exporter(sequence);
        let preflight = export.preflight_video(&options(AudioPolicy::Drop)).unwrap();
        assert_eq!(preflight.chapter_count, 2);
        assert_eq!(preflight.duration, Duration::from_secs(1));
        assert!(preflight.warnings.is_empty());
        let output = source_directory.join("continuous.mp4");
        let (frames, events) = run(&export, &output, options(AudioPolicy::Drop));
        assert_eq!(frames, 10);
        assert_eq!(decoded(&output), expected);
        for is_encoder in [true, false] {
            assert_eq!(
                events
                    .iter()
                    .filter(|event| if is_encoder {
                        matches!(event, ExportEvent::EncoderSelected(_))
                    } else {
                        matches!(event, ExportEvent::BackendSelected(_))
                    })
                    .count(),
                1
            );
        }
        if total == 0 {
            let available =
                RecordingSequence::new(vec![InputSet::discover(first).unwrap()]).unwrap();
            assert!(!available.complete);
            assert!(available.warnings.is_empty());
            let output = source_directory.join("available.mp4");
            assert_eq!(
                run(&exporter(available), &output, options(AudioPolicy::Drop)).0,
                5
            );
        }
    }
}

fn audio_packets(path: &Path) -> Vec<(i64, i64, Vec<u8>)> {
    ffmpeg::init().unwrap();
    let mut input = ffmpeg::format::input(path).unwrap();
    let mut packets = Vec::new();
    for (stream, packet) in input.packets() {
        if stream.parameters().medium() != ffmpeg::media::Type::Audio {
            continue;
        }
        let time = packet
            .pts()
            .unwrap()
            .rescale(stream.time_base(), (1, 1_000_000));
        let end =
            (packet.pts().unwrap() + packet.duration()).rescale(stream.time_base(), (1, 1_000_000));
        packets.push((time, end, packet.data().unwrap().to_vec()));
    }
    packets
}

fn assert_audio_matches(actual: &[(i64, Vec<u8>)], expected: &[(i64, Vec<u8>)]) {
    assert_eq!(actual.len(), expected.len(), "copied audio packet count");
    for (index, ((actual_pts, actual_payload), (expected_pts, expected_payload))) in
        actual.iter().zip(expected).enumerate()
    {
        assert_eq!(actual_pts, expected_pts, "audio packet {index} timestamp");
        assert_eq!(
            actual_payload, expected_payload,
            "audio packet {index} payload"
        );
    }
}

#[test]
fn unpack_preserves_submillisecond_audio_offset_in_the_playable_copy() {
    let directory = tempfile::tempdir().unwrap();
    let input = source(directory.path(), 0, 1, true);
    let sequence = RecordingSequence::single(InputSet::discover(&input).unwrap()).unwrap();
    let output = directory.path().join("archive");
    insta360_rs::extract_sequence(
        &sequence,
        &output,
        &std::sync::atomic::AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    let packets = |path: &Path| {
        audio_packets(path)
            .into_iter()
            .map(|(pts, _, payload)| (pts, payload))
            .collect::<Vec<_>>()
    };
    let expected = packets(&input);
    assert_ne!(expected[0].0 % 1_000, 0);
    assert_audio_matches(&packets(&output.join("audio_001.m4a")), &expected);
}

fn unpack_delayed_audio(
    directory: &Path,
    rate: &str,
    offset: i64,
) -> insta360_rs::ExtractionReport {
    let input = directory.join("first.insv");
    let second = directory.join("second.insv");
    let result = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc2=size=64x64:rate={rate}:duration=0.065"),
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=512:sample_rate=48000:duration=0.15",
            "-map",
            "0:v",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-af",
            &format!("asetpts=PTS+{offset}"),
            "-c:v",
            "mpeg4",
            "-g",
            "1",
            "-c:a",
            "aac",
            "-threads",
            "1",
            "-movie_timescale",
            "48000",
            "-f",
            "mp4",
        ])
        .arg(&input)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    fs::copy(&input, &second).unwrap();
    let chapters = [input, second]
        .into_iter()
        .enumerate()
        .map(|(index, path)| {
            fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(&tail(index as u32, 2))
                .unwrap();
            InputSet::discover(path).unwrap()
        })
        .collect();
    let sequence = RecordingSequence::new(chapters).unwrap();
    insta360_rs::extract_sequence(
        &sequence,
        directory.join("archive"),
        &std::sync::atomic::AtomicBool::new(false),
        |_| {},
    )
    .unwrap()
}

#[test]
fn unpack_audio_starts_before_fractional_video_end_in_each_chapter() {
    // Two frames at 30000/1001 Hz end at 3203.2 samples. At 30 Hz they end
    // exactly at 3200 samples, even though Duration rounds up by 1/3 ns.
    let packets = |path: &Path| {
        let mut input = ffmpeg::format::input(path).unwrap();
        input
            .packets()
            .filter(|(stream, _)| stream.parameters().medium() == ffmpeg::media::Type::Audio)
            .map(|(stream, packet)| {
                assert_eq!(stream.time_base(), ffmpeg::Rational(1, 48_000));
                (packet.pts().unwrap(), packet.data().unwrap().to_vec())
            })
            .collect::<Vec<_>>()
    };
    for (rate, delay, boundary, keep) in [("30000/1001", 1155, 3203, 4), ("30", 1152, 3200, 3)] {
        let dir = tempfile::tempdir().unwrap();
        let report = unpack_delayed_audio(dir.path(), rate, delay);
        let original = packets(&dir.path().join("first.insv"));
        assert_eq!(original[3].0, boundary);
        let expected = [0, boundary]
            .into_iter()
            .flat_map(|start| {
                original
                    .iter()
                    .take(keep)
                    .map(move |(pts, data)| (pts + start, data.clone()))
            })
            .collect::<Vec<_>>();
        assert_audio_matches(
            &packets(&report.output_dir.join("audio_001.m4a")),
            &expected,
        );
    }
}

#[test]
fn unpack_audio_entirely_after_video_has_no_empty_playable_copy() {
    let dir = tempfile::tempdir().unwrap();
    let report = unpack_delayed_audio(dir.path(), "30", 9600);
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(report.manifest_path).unwrap()).unwrap();
    let copy = &manifest["continuous_streams"][2];
    let originals = audio_packets(&dir.path().join("first.insv"));
    assert!(!originals.is_empty());
    assert_eq!(copy["packet_count"], 0);
    assert_eq!(copy["boundary_packets_omitted"], 2 * originals.len());
    assert!(copy["media_file"].is_null(), "{copy}");
    assert!(!report.output_dir.join("audio_001.m4a").exists());
    assert!(report.output_dir.join("camera_A.mp4").is_file());
    assert!(report
        .warnings
        .iter()
        .any(|warning| warning.contains("audio_001.m4a")));
}

#[test]
fn audio_copy_tests_complete_packets_before_rounding_to_microseconds() {
    let directory = tempfile::tempdir().unwrap();
    let input = source(directory.path(), 0, 1, true);
    let packets = audio_packets(&input);
    let exporter = exporter(RecordingSequence::single(InputSet::discover(input).unwrap()).unwrap());
    // The second AAC packet ends at 50 ms + 1024 / 48000 s.
    assert_eq!(packets[1].0, 50_000);
    for (end_ns, count) in [(71_333_333, 1), (71_333_334, 2)] {
        let path = directory.path().join(format!("cut-{end_ns}.mp4"));
        let trim = VideoExportOptions {
            duration: Some(Duration::from_nanos(end_ns)),
            ..options(AudioPolicy::Copy)
        };
        assert_eq!(run(&exporter, &path, trim).0, 1);
        let actual = audio_packets(&path);
        assert_eq!(actual, packets[..count], "trim ends at {end_ns} ns");
    }
}

#[test]
fn audio_copy_preserves_packet_payload_order_and_video_offset_across_chapters() {
    let directory = tempfile::tempdir().unwrap();
    let a = source(directory.path(), 0, 2, true);
    let b = source(directory.path(), 1, 2, true);
    let mut expected = Vec::new();
    for (index, path) in [&a, &b].into_iter().enumerate() {
        let packets = audio_packets(path);
        assert!(
            packets
                .last()
                .is_some_and(|(pts, end, _)| *pts < 500_000 && *end > 500_000),
            "fixture must exercise an AAC packet crossing the chapter boundary"
        );
        expected.extend(
            packets
                .into_iter()
                .filter(|(pts, end, _)| *pts >= 0 && *end <= 500_000)
                .map(|(pts, end, payload)| {
                    (
                        pts + index as i64 * 500_000,
                        end + index as i64 * 500_000,
                        payload,
                    )
                }),
        );
    }
    let exporter = exporter(
        RecordingSequence::new(vec![
            InputSet::discover(a).unwrap(),
            InputSet::discover(b).unwrap(),
        ])
        .unwrap(),
    );
    assert_eq!(
        exporter
            .preflight_video(&options(AudioPolicy::Copy))
            .unwrap()
            .audio_tracks,
        1
    );
    let path = directory.path().join("audio.mp4");
    let (_, events) = run(&exporter, &path, options(AudioPolicy::Copy));
    assert!(events.iter().any(
        |event| matches!(event, ExportEvent::EncoderSelected(report) if report.audio_tracks == 1)
    ));
    let actual: Vec<_> = audio_packets(&path)
        .into_iter()
        .map(|(pts, _, payload)| (pts, payload))
        .collect();
    assert!(!actual.is_empty());
    assert!(
        actual[0].0 > 0,
        "audio retains its positive offset from the video origin"
    );
    assert_ne!(
        expected[0].0 % 1000,
        0,
        "fixture must exercise a sub-millisecond audio offset"
    );
    assert_audio_matches(
        &actual,
        &expected
            .iter()
            .map(|(pts, _, payload)| (*pts, payload.clone()))
            .collect::<Vec<_>>(),
    );
    let clipped = directory.path().join("clipped-audio.mp4");
    assert_eq!(
        run(
            &exporter,
            &clipped,
            VideoExportOptions {
                start: Some(Duration::from_millis(200)),
                duration: Some(Duration::from_millis(400)),
                ..options(AudioPolicy::Copy)
            }
        )
        .0,
        4
    );
    let expected: Vec<_> = expected
        .into_iter()
        .filter(|(pts, end, _)| *pts >= 200_000 && *end <= 600_000)
        .map(|(pts, _, payload)| (pts - 200_000, payload))
        .collect();
    let actual: Vec<_> = audio_packets(&clipped)
        .into_iter()
        .map(|(pts, _, payload)| (pts, payload))
        .collect();
    assert_ne!(
        expected[0].0 % 1000,
        0,
        "clipped fixture must exercise a sub-millisecond audio offset"
    );
    assert_audio_matches(&actual, &expected);
}

fn with_audio_tracks(directory: &Path, index: u32, codecs: &[&str]) -> PathBuf {
    with_audio_roles(directory, index, codecs, 0, 0)
}

fn with_audio_roles(
    directory: &Path,
    index: u32,
    codecs: &[&str],
    english: usize,
    default: usize,
) -> PathBuf {
    let video = source(directory, index, 2, false);
    let path = directory.join(format!("audio-tracks-{index}.insv"));
    let mut command = Command::new("ffmpeg");
    command.args(["-v", "error", "-i"]).arg(&video);
    for (index, _) in codecs.iter().enumerate() {
        command.args([
            "-f",
            "lavfi",
            "-i",
            &format!(
                "sine=frequency={}:sample_rate=48000:duration=0.5",
                500 + index * 200
            ),
        ]);
    }
    command.args(["-map", "0:v", "-c:v", "copy"]);
    let label = format!("handler_name=chapter-{index}");
    for (index, codec) in codecs.iter().enumerate() {
        command.args([
            "-map",
            &format!("{}:a", index + 1),
            &format!("-c:a:{index}"),
            codec,
            &format!("-metadata:s:a:{index}"),
            if index == english {
                "language=eng"
            } else {
                "language=fra"
            },
            &format!("-metadata:s:a:{index}"),
            &label,
            &format!("-disposition:a:{index}"),
            if index == default { "default" } else { "0" },
        ]);
    }
    let output = command.args(["-f", "mp4"]).arg(&path).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(&tail(index, 2))
        .unwrap();
    path
}

#[derive(Debug, PartialEq, Eq)]
struct AudioTrackSnapshot {
    codec: ffmpeg::codec::Id,
    language: String,
    disposition: i32,
    packets: Vec<(i64, i64, Vec<u8>)>,
}

fn audio_tracks(path: &Path) -> Vec<AudioTrackSnapshot> {
    ffmpeg::init().unwrap();
    let mut input = ffmpeg::format::input(path).unwrap();
    let indices: Vec<_> = input
        .streams()
        .filter(|stream| stream.parameters().medium() == ffmpeg::media::Type::Audio)
        .map(|stream| stream.index())
        .collect();
    let mut result: Vec<_> = indices
        .iter()
        .map(|index| {
            let stream = input.stream(*index).unwrap();
            AudioTrackSnapshot {
                codec: stream.parameters().id(),
                language: stream.metadata().get("language").unwrap().to_owned(),
                // SAFETY: the input owns the live stream during this scalar read.
                disposition: unsafe { (*stream.as_ptr()).disposition },
                packets: Vec::new(),
            }
        })
        .collect();
    for (stream, packet) in input.packets() {
        if let Some(index) = indices.iter().position(|index| *index == stream.index()) {
            result[index].packets.push((
                packet
                    .pts()
                    .unwrap()
                    .rescale(stream.time_base(), (1, 1_000_000)),
                (packet.pts().unwrap() + packet.duration())
                    .rescale(stream.time_base(), (1, 1_000_000)),
                packet.data().unwrap().to_vec(),
            ));
        }
    }
    result
}

#[test]
fn audio_tail_does_not_collect_the_rest_of_a_longer_track() {
    let dir = tempfile::tempdir().unwrap();
    // The first track ends before the cut. The second continues for
    // more than 65,536 AAC packets, enough to overflow the bounded queue.
    let input = dir.path().join("unequal.insv");
    let output = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=s=64x64:r=1:d=1400",
        ])
        .args(["-f", "lavfi", "-i", "sine=sample_rate=48000:duration=0.1"])
        .args(["-f", "lavfi", "-i", "anullsrc=r=48000:d=1400"])
        .args(["-map", "0:v", "-map", "0:v", "-map", "1:a", "-map", "2:a"])
        .args(["-c:v", "mpeg4", "-g", "1", "-c:a", "aac", "-f", "mp4"])
        .arg(&input)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::OpenOptions::new()
        .append(true)
        .open(&input)
        .unwrap()
        .write_all(&tail(0, 1))
        .unwrap();
    let sequence = RecordingSequence::single(InputSet::discover(&input).unwrap()).unwrap();
    let export = exporter(sequence);
    let options = VideoExportOptions {
        duration: Some(Duration::from_millis(500)),
        ..options(AudioPolicy::Copy)
    };
    let clipped = dir.path().join("clipped.mp4");
    assert_eq!(run(&export, &clipped, options).0, 1);
    let mut expected = audio_tracks(&input);
    assert_eq!(expected.len(), 2);
    for track in &mut expected {
        track
            .packets
            .retain(|(pts, end, _)| *pts >= 0 && *end <= 500_000);
    }
    assert!(!expected[0].packets.is_empty());
    assert!(expected[0].packets.len() < expected[1].packets.len());
    assert_eq!(audio_tracks(&clipped), expected);
}

#[test]
fn mixed_aac_alac_tracks_preserve_packets_tags_and_dispositions_after_nonframe_cut() {
    let directory = tempfile::tempdir().unwrap();
    let first = with_audio_tracks(directory.path(), 0, &["aac", "alac"]);
    let second = with_audio_tracks(directory.path(), 1, &["aac", "alac"]);
    let mut expected = audio_tracks(&first);
    let second_tracks = audio_tracks(&second);
    for (track, second) in expected.iter_mut().zip(second_tracks) {
        track
            .packets
            .retain(|(pts, end, _)| *pts >= 0 && *end <= 500_000);
        track.packets.extend(
            second
                .packets
                .into_iter()
                .filter(|(pts, end, _)| *pts >= 0 && *end <= 500_000)
                .map(|(pts, end, payload)| (pts + 500_000, end + 500_000, payload)),
        );
        // The 250 ms cut's first retained video frame is at 300 ms. Both audio
        // tracks use that same origin, never their independent first packet.
        track
            .packets
            .retain(|(pts, end, _)| *pts >= 300_000 && *end <= 850_000);
        for (pts, end, _) in &mut track.packets {
            *pts -= 300_000;
            *end -= 300_000;
        }
    }
    let exporter = exporter(
        RecordingSequence::new(vec![
            InputSet::discover(first).unwrap(),
            InputSet::discover(second).unwrap(),
        ])
        .unwrap(),
    );
    let options = VideoExportOptions {
        start: Some(Duration::from_millis(250)),
        duration: Some(Duration::from_millis(600)),
        ..options(AudioPolicy::Copy)
    };
    assert_eq!(exporter.preflight_video(&options).unwrap().audio_tracks, 2);
    let output = directory.path().join("mixed.mp4");
    let (frames, events) = run(&exporter, &output, options);
    assert_eq!(frames, 6);
    assert!(events.iter().any(
        |event| matches!(event, ExportEvent::EncoderSelected(report) if report.audio_tracks == 2)
    ));
    let actual = audio_tracks(&output);
    assert_eq!(actual.len(), expected.len());
    for (actual, expected) in actual.iter().zip(expected) {
        assert_eq!(actual.codec, expected.codec);
        assert_eq!(actual.language, expected.language);
        assert_eq!(actual.disposition, expected.disposition);
        assert!(!actual.packets.is_empty());
        assert_audio_matches(
            &actual
                .packets
                .iter()
                .map(|(pts, _, payload)| (*pts, payload.clone()))
                .collect::<Vec<_>>(),
            &expected
                .packets
                .iter()
                .map(|(pts, _, payload)| (*pts, payload.clone()))
                .collect::<Vec<_>>(),
        );
    }
}

#[test]
fn audio_language_changes_cannot_relabel_tracks_between_chapters() {
    check_audio_roles(1, 0);
}

#[test]
fn audio_disposition_changes_cannot_relabel_tracks_between_chapters() {
    check_audio_roles(0, 1);
}

fn check_audio_roles(english: usize, default: usize) {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    let first = with_audio_tracks(dir, 0, &["aac"; 3]);
    let second = with_audio_roles(dir, 1, &["aac"; 3], english, default);
    let original = [audio_tracks(&first), audio_tracks(&second)];
    assert!(original.iter().all(|tracks| tracks.len() == 3));
    for (i, (a, b)) in original[0].iter().zip(&original[1]).enumerate() {
        assert_eq!(a.codec, b.codec);
        assert_eq!(a.language != b.language, english == 1 && i < 2);
        assert_eq!(a.disposition != b.disposition, default == 1 && i < 2);
    }
    let sequence = RecordingSequence::new(vec![
        InputSet::discover(first).unwrap(),
        InputSet::discover(second).unwrap(),
    ])
    .unwrap();
    let exporter = exporter(sequence.clone());
    let copy = options(AudioPolicy::Copy);
    let output = dir.join("copy.mp4");
    let inspected = exporter.preflight_video(&copy);
    let exported = exporter.export_video(&output, copy).wait();

    let archive = dir.join("archive");
    let report = insta360_rs::extract_sequence(
        &sequence,
        &archive,
        &std::sync::atomic::AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(report.manifest_path).unwrap()).unwrap();
    for (chapter, tracks) in original.iter().enumerate() {
        for (i, track) in tracks.iter().enumerate() {
            let payload = &manifest["inputs"][chapter]["media"]["streams"][i + 2]["packet_payload"];
            let bundle = fs::read(archive.join(payload["path"].as_str().unwrap())).unwrap();
            let offset = payload["offset"].as_u64().unwrap() as usize;
            let size = payload["size"].as_u64().unwrap() as usize;
            let expected = track
                .packets
                .iter()
                .flat_map(|(_, _, bytes)| bytes)
                .copied()
                .collect::<Vec<_>>();
            assert_eq!(&bundle[offset..offset + size], expected);
        }
    }
    let copies = manifest["continuous_streams"].as_array().unwrap();
    assert_eq!(copies.len(), 5);
    assert_eq!(
        copies
            .iter()
            .map(|s| s["media_file"].is_string())
            .collect::<Vec<_>>(),
        [true, true, false, false, true],
    );
    assert!(!archive.join("audio_001.m4a").exists());
    assert!(!archive.join("audio_002.m4a").exists());
    assert!(archive.join("audio_003.m4a").is_file());
    assert!(matches!(
        inspected,
        Err(insta360_rs::Error::MissingCapability(_))
    ));
    assert!(matches!(
        exported,
        Err(insta360_rs::Error::MissingCapability(_))
    ));
    assert!(!output.exists());
    assert!(report
        .warnings
        .iter()
        .any(|warning| warning.contains("audio track")));
    assert_eq!(run(&exporter, &output, options(AudioPolicy::Drop)).0, 10);
    assert!(audio_tracks(&output).is_empty());
}

#[test]
fn incompatible_audio_layouts_fail_preflight_and_export_but_can_be_dropped() {
    for codecs in [vec!["alac"], vec!["aac", "alac"], vec!["ac3"]] {
        let directory = tempfile::tempdir().unwrap();
        let first = with_audio_tracks(directory.path(), 0, &["aac"]);
        let second = with_audio_tracks(directory.path(), 1, &codecs);
        let exporter = exporter(
            RecordingSequence::new(vec![
                InputSet::discover(first).unwrap(),
                InputSet::discover(second).unwrap(),
            ])
            .unwrap(),
        );
        let copy = options(AudioPolicy::Copy);
        assert!(matches!(
            exporter.preflight_video(&copy),
            Err(insta360_rs::Error::MissingCapability(_))
        ));
        let output = directory.path().join("copy.mp4");
        assert!(matches!(
            exporter.export_video(&output, copy).wait(),
            Err(insta360_rs::Error::MissingCapability(_))
        ));
        assert!(!output.exists());
        assert!(exporter
            .preflight_video(&options(AudioPolicy::Drop))
            .is_ok());
        assert_eq!(run(&exporter, &output, options(AudioPolicy::Drop)).0, 10);
        assert!(audio_tracks(&output).is_empty());
    }
}

#[test]
fn silent_copy_preflight_validation_cancellation_and_no_clobber_are_explicit() {
    let directory = tempfile::tempdir().unwrap();
    let source = source(directory.path(), 0, 1, false);
    let exporter =
        exporter(RecordingSequence::single(InputSet::discover(source).unwrap()).unwrap());
    let report = exporter
        .preflight_video(&options(AudioPolicy::Copy))
        .unwrap();
    assert_eq!(report.audio_tracks, 0);
    assert!(report
        .warnings
        .iter()
        .any(|warning| warning.contains("no audio")));
    let invalid = VideoExportOptions {
        quality: 0,
        ..options(AudioPolicy::Drop)
    };
    assert!(exporter.preflight_video(&invalid).is_err());
    let path = directory.path().join("cancel.mp4");
    let job = exporter.export_video(&path, options(AudioPolicy::Drop));
    job.cancel();
    assert!(job.wait().is_err());
    assert!(!path.exists());
    let path = directory.path().join("existing.mp4");
    fs::write(&path, b"original").unwrap();
    assert!(exporter
        .export_video(&path, options(AudioPolicy::Drop))
        .wait()
        .is_err());
    assert_eq!(fs::read(&path).unwrap(), b"original");
    assert!(!fs::read_dir(directory.path()).unwrap().any(|entry| entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .contains(".insta360-rs-part")));
}

#[test]
fn preflight_rejects_unknown_lens_order_before_export_confirmation() {
    use std::io::{Seek, SeekFrom};
    let directory = tempfile::tempdir().unwrap();
    let source = source(directory.path(), 0, 1, false);
    {
        // Windows append-only handles cannot truncate the original metadata tail.
        let mut file = fs::OpenOptions::new().write(true).open(&source).unwrap();
        let offset = file.metadata().unwrap().len() - tail(0, 1).len() as u64;
        file.set_len(offset).unwrap();
        file.seek(SeekFrom::Start(offset)).unwrap();
        file.write_all(&tail_with_stream_type(0, 1, 0)).unwrap();
    }
    let sequence = RecordingSequence::single(InputSet::discover(source).unwrap()).unwrap();
    assert_eq!(
        sequence.chapters[0]
            .inspection
            .metadata
            .reverse_video_track_order,
        None
    );
    let exporter = exporter(sequence);
    let output = directory.path().join("unknown-order.mp4");
    let error = exporter
        .export_video(&output, options(AudioPolicy::Drop))
        .wait()
        .unwrap_err();
    assert!(error.to_string().contains("camera A/B"), "{error}");
    let error = exporter
        .preflight_video(&options(AudioPolicy::Drop))
        .unwrap_err();
    assert!(error.to_string().contains("camera A/B"), "{error}");
    assert!(!output.exists());
}

#[test]
fn repeated_preflight_and_competing_exports_publish_once_without_leaking_temporary_files() {
    let directory = tempfile::tempdir().unwrap();
    let first = source(directory.path(), 0, 2, true);
    let second = source(directory.path(), 1, 2, true);
    let exporter = exporter(
        RecordingSequence::new(vec![
            InputSet::discover(first).unwrap(),
            InputSet::discover(second).unwrap(),
        ])
        .unwrap(),
    );
    let options = options(AudioPolicy::Copy);
    let expected = exporter.preflight_video(&options).unwrap();
    for _ in 0..16 {
        assert_eq!(exporter.preflight_video(&options).unwrap(), expected);
    }
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
    let output = directory.path().join("competing.mp4");
    let jobs: Vec<_> = (0..6)
        .map(|_| exporter.export_video(&output, options.clone()))
        .collect();
    let results: Vec<_> = jobs.into_iter().map(|job| job.wait()).collect();
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        results
            .into_iter()
            .find_map(Result::ok)
            .unwrap()
            .frames_written,
        10
    );
    assert_eq!(decoded(&output).len(), 128 * 64 * 3 * 10);
    assert!(!audio_packets(&output).is_empty());
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 3);
}

#[test]
fn completed_video_handoff_never_reopens_a_replaced_destination() {
    use std::io::Read;
    let directory = tempfile::tempdir().unwrap();
    let input = source(directory.path(), 0, 1, false);
    let recording = RecordingSequence::single(InputSet::discover(input).unwrap()).unwrap();
    let path = directory.path().join("movie.mp4");
    let moved = directory.path().join("original.mp4");
    let job = exporter(recording).export_video(&path, options(AudioPolicy::Drop));
    while !job.is_finished() {
        let _ = job.recv_event_timeout(Duration::from_millis(10));
    }
    fs::rename(&path, &moved).unwrap();
    fs::write(&path, b"replacement").unwrap();
    let (report, video) = job.wait_with_video().unwrap();
    assert_eq!(report.frames_written, 10);
    let mut bytes = vec![];
    video.file().read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, fs::read(&moved).unwrap());
    assert!(video.verify().is_err());
    assert!(insta360_rs::staging::verify_file(&moved, video.file()).is_ok());
    assert_eq!(fs::read(&path).unwrap(), b"replacement");
}

#[test]
fn prepared_exports_reject_replacement_during_discovery() {
    let root = tempfile::tempdir().unwrap();
    let source = source(root.path(), 0, 1, false);
    let selected = root.path().join("selected");
    let original = root.path().join("original");
    fs::create_dir(&selected).unwrap();
    let movie = insta360_rs::media::VideoDestination::new(&selected.join("movie.mp4")).unwrap();
    let frames = insta360_rs::staging::DirectoryPlan::new(&selected).unwrap();
    fs::rename(&selected, &original).unwrap();
    fs::create_dir(&selected).unwrap();
    let exporter =
        exporter(RecordingSequence::single(InputSet::discover(source).unwrap()).unwrap());
    let stills = exporter.export_frames_to(
        frames,
        insta360_rs::FrameSelection::Indices(vec![0]),
        insta360_rs::ImageExportOptions::default(),
    );
    for job in [
        stills,
        exporter.export_video_to(movie, options(AudioPolicy::Drop)),
    ] {
        let error = job.wait().unwrap_err();
        assert!(error.to_string().contains("replaced"), "{error}");
    }
    for path in [selected, original] {
        assert_eq!(fs::read_dir(path).unwrap().count(), 0);
    }
}
