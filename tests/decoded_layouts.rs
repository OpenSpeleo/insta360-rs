#![cfg(feature = "media")]

//! Independent encoded fixtures for the decoded source adapters. These establish
//! layout, identity and export contracts, not physical-camera calibration.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use insta360_rs::media::Exporter;
use insta360_rs::paired::{PairedPreviewReader, PreviewAcceleration};
use insta360_rs::{
    AudioPolicy, EquirectangularProjection, FrameSelection, FrameSource, ImageExportOptions,
    InputSet, MediaAcceleration, PairedReader, ProcessingBackend, RecordingSequence,
    RollingShutterCorrection, Stabilization, StitchConfig, VideoExportOptions,
};

#[derive(Clone, Copy, Debug)]
enum Layout {
    Tracks,
    Legacy,
    Packed,
}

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

fn offset(lens_type: u32, version: u8) -> String {
    let mut fields = vec!["2".to_owned()];
    for cx in [32.0, 96.0] {
        let mut values = if version == 2 {
            vec![
                30.0, cx, 32.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0,
            ]
        } else {
            let mut values = vec![1.0, 26.0, 26.0, cx, 32.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
            values.extend(vec![0.0; if version == 6 { 13 } else { 5 }]);
            values
        };
        values.extend([128.0, 64.0, f64::from(lens_type)]);
        fields.extend(values.iter().map(ToString::to_string));
    }
    fields.push(((u32::from(version) << 16) | 1024).to_string());
    fields.join("_")
}

fn trailer(camera: &str, lens_type: u32, version: u8, layout: Layout) -> Vec<u8> {
    trailer_with_fields(camera, lens_type, version, layout, &[])
}

fn trailer_with_fields(
    camera: &str,
    lens_type: u32,
    version: u8,
    layout: Layout,
    extra: &[u8],
) -> Vec<u8> {
    trailer_with_records(camera, lens_type, version, layout, extra, &[])
}

fn trailer_with_records(
    camera: &str,
    lens_type: u32,
    version: u8,
    layout: Layout,
    extra: &[u8],
    telemetry: &[(u8, &[u8])],
) -> Vec<u8> {
    let mut data = Vec::new();
    bytes(&mut data, 1, b"INDEPENDENT-LAYOUT-FIXTURE");
    if !camera.is_empty() {
        bytes(&mut data, 2, camera.as_bytes());
    }
    bytes(
        &mut data,
        match version {
            2 => 53,
            3 => 54,
            _ => 111,
        },
        offset(lens_type, version).as_bytes(),
    );
    // The split-eye cases put an explicit offset state or projection first.
    // Supply each default only when that singular tag has no override.
    if !extra.starts_with(&[0xa0, 4]) {
        integer(&mut data, 68, 0); // Explicit bare optics, independent of filename.
    }
    if !extra.starts_with(&[0x88, 8]) {
        integer(&mut data, 129, 2); // Full dual-fisheye projection.
    }
    integer(&mut data, 130, 1); // No recorded frame rotation.
    integer(
        &mut data,
        131,
        match layout {
            Layout::Tracks => 3,
            Layout::Legacy => 2,
            Layout::Packed => 1,
        },
    );
    data.extend_from_slice(extra);
    let mut payload = data.clone();
    payload.extend([1, 1]);
    payload.extend((data.len() as u32).to_le_bytes());
    let mut index = vec![0; 20];
    index[10] = 1;
    index[11] = 1;
    index[12..16].copy_from_slice(&(data.len() as u32).to_le_bytes());
    for &(id, record) in telemetry {
        index.extend([id, 0]);
        index.extend((record.len() as u32).to_le_bytes());
        index.extend((payload.len() as u32).to_le_bytes());
        payload.extend(record);
        payload.extend([0, id]);
        payload.extend((record.len() as u32).to_le_bytes());
    }
    payload.extend(&index);
    payload.extend([0, 0]);
    payload.extend((index.len() as u32).to_le_bytes());
    payload.extend([0; 32]);
    payload.extend(((payload.len() + 40) as u32).to_le_bytes());
    payload.extend(3u32.to_le_bytes());
    payload.extend(b"8db42d694ccc418790edff439fe026bf");
    let mut result = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
    result.extend(b"inst");
    result.extend(payload);
    result
}

fn run(command: &mut Command) {
    let output = command.output().expect("ffmpeg fixture prerequisite");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[allow(clippy::too_many_arguments)]
fn fixture(
    directory: &Path,
    camera: &str,
    lens_type: u32,
    version: u8,
    layout: Layout,
    frames: usize,
    origin: &str,
    audio: bool,
) -> InputSet {
    let count = if matches!(layout, Layout::Legacy) {
        2
    } else {
        1
    };
    let mut paths = Vec::new();
    for lens in 0..count {
        let path = directory.join(format!(
            "VID_fixture_{}_001.insv",
            if lens == 0 { "00" } else { "10" }
        ));
        let mut command = Command::new("ffmpeg");
        command
            .args(["-v", "error", "-nostdin", "-f", "lavfi", "-i"])
            .arg(format!(
                "color=c={}:size=64x64:rate=12",
                if lens == 0 { "red" } else { "blue" }
            ));
        if !matches!(layout, Layout::Legacy) {
            command.args(["-f", "lavfi", "-i", "color=c=blue:size=64x64:rate=12"]);
        }
        if audio {
            command.args(["-f", "lavfi", "-i"]).arg(format!(
                "sine=frequency={}:sample_rate=48000",
                440 + 220 * lens
            ));
        }
        match layout {
            Layout::Tracks => {
                command.args(["-map", "0:v", "-map", "1:v"]);
            }
            Layout::Legacy => {
                command.args(["-map", "0:v"]);
            }
            Layout::Packed => {
                command.args([
                    "-filter_complex",
                    "[0:v][1:v]hstack=inputs=2[v]",
                    "-map",
                    "[v]",
                ]);
            }
        }
        if audio {
            command.args([
                "-map",
                if matches!(layout, Layout::Legacy) {
                    "1:a"
                } else {
                    "2:a"
                },
                "-c:a",
                "aac",
            ]);
        }
        command
            .args([
                "-t",
                &(frames as f64 / 12.0).to_string(),
                "-c:v",
                "mpeg4",
                "-bf",
                "2",
                "-g",
                if lens == 0 { "12" } else { "4" },
                "-q:v",
                "2",
                "-video_track_timescale",
                if lens == 0 { "12288" } else { "90000" },
                "-output_ts_offset",
                origin,
                "-f",
                "mp4",
            ])
            .arg(&path);
        run(&mut command);
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(&trailer(camera, lens_type, version, layout))
            .unwrap();
        paths.push(path);
    }
    paths.reverse(); // Public InputSet must restore physical A/B identity.
    InputSet::new(paths).unwrap()
}

fn replace_trailer(path: &Path, media_len: u64, trailer: &[u8]) {
    // Windows append-only handles cannot truncate the previous trailer.
    let mut file = OpenOptions::new().write(true).open(path).unwrap();
    file.set_len(media_len).unwrap();
    file.seek(SeekFrom::Start(media_len)).unwrap();
    file.write_all(trailer).unwrap();
}

fn config() -> StitchConfig {
    StitchConfig {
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

fn assert_lens_colors(pair: &insta360_rs::FramePair) {
    assert_eq!((pair.a.width(), pair.a.height()), (64, 64));
    assert_eq!((pair.b.width(), pair.b.height()), (64, 64));
    // Limited-range YUV420 red and blue have independent known luma values.
    assert!(
        pair.a.data(0)[0].abs_diff(81) <= 2,
        "A must be the red _00_/left lens"
    );
    assert!(
        pair.b.data(0)[0].abs_diff(41) <= 2,
        "B must be the blue _10_/right lens"
    );
}

#[test]
fn legacy_and_packed_pairs_keep_native_identity_nonzero_origins_and_repeated_seeks() {
    for layout in [Layout::Tracks, Layout::Legacy, Layout::Packed] {
        let directory = tempfile::tempdir().unwrap();
        let inputs = fixture(
            directory.path(),
            "Insta360 ONE X2",
            41,
            3,
            layout,
            60,
            "0.25",
            false,
        );
        let sequence = RecordingSequence::single(inputs).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut serial = PairedReader::open(&sequence, Duration::ZERO).unwrap();
        let mut identities = Vec::new();
        while let Some(pair) = serial.next_pair(&cancel).unwrap() {
            assert_lens_colors(&pair);
            let sources = serial.frame_sources(&pair).unwrap();
            assert_eq!(sources[0].input_index, 0);
            assert_eq!(sources[0].stream_index, 0);
            assert_eq!(
                sources[1].input_index,
                usize::from(matches!(layout, Layout::Legacy))
            );
            assert_eq!(
                sources[1].stream_index,
                usize::from(matches!(layout, Layout::Tracks))
            );
            assert_eq!(
                sources[0].crop,
                matches!(layout, Layout::Packed).then_some([0, 0, 64, 64])
            );
            assert_eq!(
                sources[1].crop,
                matches!(layout, Layout::Packed).then_some([64, 0, 64, 64])
            );
            assert_eq!(
                pair.timestamp_micros,
                (identities.len() as f64 * 1_000_000.0 / 12.0).round() as i64
            );
            assert!(pair.source_timestamp_micros >= 250_000);
            identities.push(pair.identity());
        }
        assert_eq!(identities.len(), 60);
        let mut sampled = PairedReader::open_accelerated_range(
            &sequence,
            Duration::from_millis(500),
            Duration::from_secs(3),
        )
        .unwrap();
        let selected = sampled
            .next_pair_at_or_after(Duration::from_secs(2), &cancel)
            .unwrap()
            .unwrap();
        assert_eq!(selected.identity(), identities[24]);
        assert_lens_colors(&selected);
        let sources = sampled.frame_sources(&selected).unwrap();
        assert_eq!(
            sources[1].crop,
            matches!(layout, Layout::Packed).then_some([64, 0, 64, 64])
        );
        let stats = sampled.decode_stats();
        assert_eq!(stats.materialized_pairs, 1);
        assert!(stats.validated_pairs >= 19);
        assert!(
            stats.hardware_transfer_attempts
                <= if matches!(layout, Layout::Packed) {
                    1
                } else {
                    2
                }
        );
        let mut preview =
            PairedPreviewReader::new(&sequence, PreviewAcceleration::Software).unwrap();
        let last = preview
            .seek_pair_or_last(sequence.duration, cancel.clone())
            .unwrap();
        assert_eq!(last.identity(), identities[59]);
        assert_eq!(
            last.identity().recording_ordinal(&sequence).unwrap(),
            Some(59)
        );
        assert!(preview.next_pair(cancel.clone()).unwrap().is_none());
        for cycle in 0..3 {
            for index in [0, 59, 13, 1, 48, 31, 2, 58] {
                let time = Duration::from_micros(index * 1_000_000 / 12);
                let pair = preview.frame_at(time, cancel.clone()).unwrap();
                assert_eq!(
                    pair.identity(),
                    identities[index as usize],
                    "{layout:?} cycle {cycle}"
                );
                assert_lens_colors(&pair);
                let saved = PairedReader::open_at_pair(&sequence, pair.identity())
                    .unwrap()
                    .next_pair(&cancel)
                    .unwrap()
                    .unwrap();
                assert_eq!(saved.identity(), pair.identity());
                assert_lens_colors(&saved);
            }
            cancel.store(true, Ordering::Relaxed);
            assert!(matches!(
                preview.frame_at(Duration::ZERO, cancel.clone()),
                Err(insta360_rs::Error::Cancelled)
            ));
            cancel.store(false, Ordering::Relaxed);
        }
    }
}

#[test]
fn decoder_provenance_uses_actual_stream_indexes_with_audio_first() {
    for layout in [Layout::Tracks, Layout::Legacy, Layout::Packed] {
        let directory = tempfile::tempdir().unwrap();
        let inputs = fixture(
            directory.path(),
            "Insta360 ONE X2",
            41,
            3,
            layout,
            4,
            "0",
            true,
        );
        // Reorder the actual container streams independently of the metadata's
        // video ordinal. Both legacy inputs now have audio 0 and video 1.
        for path in inputs.paths() {
            let remux = directory.path().join("audio-first.mp4");
            run(Command::new("ffmpeg")
                .args(["-v", "error", "-nostdin", "-i"])
                .arg(path)
                .args(["-map", "0:a", "-map", "0:v", "-c", "copy", "-f", "mp4"])
                .arg(&remux));
            OpenOptions::new()
                .append(true)
                .open(&remux)
                .unwrap()
                .write_all(&trailer("Insta360 ONE X2", 41, 3, layout))
                .unwrap();
            fs::rename(remux, path).unwrap();
        }
        let mut sequence = RecordingSequence::single(inputs).unwrap();
        for reverse in [false, true] {
            // Only two physical video tracks can exchange stream ownership.
            sequence.chapters[0]
                .inspection
                .metadata
                .reverse_video_track_order = Some(reverse);
            let mut reader = PairedReader::open(&sequence, Duration::ZERO).unwrap();
            let mut pair = reader.next_pair(&AtomicBool::new(false)).unwrap().unwrap();
            let actual = reader.frame_sources(&pair).unwrap();
            let expected = match layout {
                Layout::Tracks => [
                    FrameSource {
                        input_index: 0,
                        stream_index: if reverse { 2 } else { 1 },
                        crop: None,
                    },
                    FrameSource {
                        input_index: 0,
                        stream_index: if reverse { 1 } else { 2 },
                        crop: None,
                    },
                ],
                Layout::Legacy => [
                    FrameSource {
                        input_index: 0,
                        stream_index: 1,
                        crop: None,
                    },
                    FrameSource {
                        input_index: 1,
                        stream_index: 1,
                        crop: None,
                    },
                ],
                Layout::Packed => [
                    FrameSource {
                        input_index: 0,
                        stream_index: 1,
                        crop: Some([0, 0, 64, 64]),
                    },
                    FrameSource {
                        input_index: 0,
                        stream_index: 1,
                        crop: Some([64, 0, 64, 64]),
                    },
                ],
            };
            assert_eq!(actual, expected, "{layout:?}, reverse={reverse}");
            pair.chapter_index += 1;
            assert!(reader.frame_sources(&pair).is_err());
        }
    }
}

#[test]
fn all_registered_bare_camera_families_export_images_and_video_with_motion_off() {
    for (camera, lens, version, layout) in [
        ("Insta360 ONE", 13, 2, Layout::Packed),
        ("Insta360 ONE R", 33, 3, Layout::Legacy),
        ("Insta360 ONE RS", 33, 3, Layout::Tracks),
        ("Insta360 ONE RS 1-Inch 360 Edition", 62, 3, Layout::Packed),
        ("Insta360 X4 Air", 131, 6, Layout::Tracks),
        ("B2", 142, 6, Layout::Packed),
        ("Insta360 ONE X", 19, 2, Layout::Legacy),
        ("Insta360 ONE X2", 41, 3, Layout::Packed),
        ("Insta360 X3", 70, 3, Layout::Tracks),
        ("Insta360 X4", 71, 3, Layout::Legacy),
        ("Insta360 X5", 113, 6, Layout::Packed),
        ("Insta360 X6", 193, 6, Layout::Tracks),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let inputs = fixture(
            directory.path(),
            camera,
            lens,
            version,
            layout,
            6,
            "0",
            false,
        );
        let exporter = Exporter::new(inputs, config()).unwrap();
        let options = VideoExportOptions {
            audio: AudioPolicy::Drop,
            acceleration: MediaAcceleration::Software,
            ..VideoExportOptions::default()
        };
        assert_eq!(
            exporter.preflight_video(&options).unwrap().frame_rate,
            12.0,
            "{camera}"
        );
        let image = exporter
            .export_frames(
                directory.path().join("frames"),
                FrameSelection::Indices(vec![0, 5]),
                ImageExportOptions::default(),
            )
            .wait()
            .unwrap();
        assert_eq!(image.frames_written, 2);
        for path in &image.outputs {
            let rgb = image::open(path).unwrap().into_rgb8();
            assert_eq!(rgb.dimensions(), (128, 64));
            assert!(
                rgb.pixels().any(|pixel| pixel[0] > 200 && pixel[2] < 40),
                "{camera}: red camera A survives stitching"
            );
            assert!(
                rgb.pixels().any(|pixel| pixel[2] > 200 && pixel[0] < 40),
                "{camera}: blue camera B survives stitching"
            );
        }
        let video = exporter
            .export_video(directory.path().join("result.mp4"), options)
            .wait()
            .unwrap();
        assert_eq!(video.frames_written, 6, "{camera}");
    }
}

#[test]
fn legacy_audio_stream_collisions_keep_both_original_packet_payloads() {
    let directory = tempfile::tempdir().unwrap();
    let inputs = fixture(
        directory.path(),
        "Insta360 ONE X2",
        41,
        3,
        Layout::Legacy,
        24,
        "0",
        true,
    );
    let sequence = RecordingSequence::single(inputs.clone()).unwrap();
    let mut expected: BTreeMap<usize, Vec<Vec<u8>>> = BTreeMap::new();
    let mut offset = 0;
    for path in inputs.paths() {
        let mut input = ffmpeg_next::format::input(path).unwrap();
        let count = input.nb_streams() as usize;
        for (stream, packet) in input.packets() {
            if stream.parameters().medium() == ffmpeg_next::media::Type::Audio {
                expected
                    .entry(offset + stream.index())
                    .or_default()
                    .push(packet.data().unwrap().to_vec());
            }
        }
        offset += count;
    }
    assert_eq!(expected.len(), 2);
    let mut reader = PairedReader::open(&sequence, Duration::ZERO).unwrap();
    reader.enable_audio();
    let mut actual: BTreeMap<usize, Vec<Vec<u8>>> = BTreeMap::new();
    loop {
        let next = reader.next_pair(&AtomicBool::new(false)).unwrap();
        for (chapter, packet) in reader.take_audio_packets() {
            assert_eq!(chapter, 0);
            actual
                .entry(packet.stream())
                .or_default()
                .push(packet.data().unwrap().to_vec());
        }
        if next.is_none() {
            break;
        }
    }
    assert_eq!(actual, expected);
    let exporter = Exporter::from_sequence(sequence, config()).unwrap();
    let options = VideoExportOptions {
        acceleration: MediaAcceleration::Software,
        ..VideoExportOptions::default()
    };
    assert_eq!(exporter.preflight_video(&options).unwrap().audio_tracks, 2);
    let output = directory.path().join("audio.mp4");
    assert_eq!(
        exporter
            .export_video(&output, options)
            .wait()
            .unwrap()
            .frames_written,
        24
    );
    let result = ffmpeg_next::format::input(&output).unwrap();
    assert_eq!(
        result
            .streams()
            .filter(|stream| stream.parameters().medium() == ffmpeg_next::media::Type::Audio)
            .count(),
        2
    );
    let mut expected_tracks = Vec::new();
    for path in inputs.paths() {
        let mut input = ffmpeg_next::format::input(path).unwrap();
        let mut complete = Vec::new();
        for (stream, packet) in input.packets() {
            if stream.parameters().medium() != ffmpeg_next::media::Type::Audio {
                continue;
            }
            let pts = packet.pts().unwrap();
            let base = stream.time_base();
            let end_ticks = i128::from(pts + packet.duration()) * i128::from(base.numerator());
            if pts >= 0 && end_ticks <= 2 * i128::from(base.denominator()) {
                complete.push(packet.data().unwrap().to_vec());
            }
        }
        expected_tracks.push(complete);
    }
    let mut encoded = ffmpeg_next::format::input(&output).unwrap();
    let mut actual_tracks: BTreeMap<usize, Vec<Vec<u8>>> = BTreeMap::new();
    for (stream, packet) in encoded.packets() {
        if stream.parameters().medium() == ffmpeg_next::media::Type::Audio {
            actual_tracks
                .entry(stream.index())
                .or_default()
                .push(packet.data().unwrap().to_vec());
        }
    }
    assert_eq!(
        actual_tracks.into_values().collect::<Vec<_>>(),
        expected_tracks
    );
}

#[test]
fn packed_layout_requires_an_unambiguous_current_offset() {
    let dir = tempfile::tempdir().unwrap();
    let camera = "Insta360 X5";
    let inputs = fixture(dir.path(), camera, 113, 6, Layout::Packed, 6, "0", false);
    let path = &inputs.paths()[0];
    let size =
        fs::metadata(path).unwrap().len() - trailer(camera, 113, 6, Layout::Packed).len() as u64;
    let current = offset(113, 6);
    // Put the cameras on opposite halves. The smaller focal length sorts
    // this contradictory declaration before the fixture's current offset.
    let reversed = current
        .replacen("_26_", "_25_", 1)
        .replacen("_96_32_", "_31_32_", 1)
        .replacen("_32_32_", "_96_32_", 1);
    for (tag, value, allowed) in [
        (111, Some(&current), true),
        (112, Some(&reversed), true),
        (111, Some(&reversed), false),
        (111, None, false),
    ] {
        let mut extra = Vec::new();
        if let Some(value) = value {
            bytes(&mut extra, tag, value.as_bytes());
        } else {
            integer(&mut extra, tag, 1);
        }
        replace_trailer(
            path,
            size,
            &trailer_with_fields(camera, 113, 6, Layout::Packed, &extra),
        );
        let sequence = RecordingSequence::single(inputs.clone()).unwrap();
        assert_eq!(
            PairedReader::open(&sequence, Duration::ZERO).is_ok(),
            allowed,
            "offset tag {tag}, value {value:?}"
        );
        assert_eq!(
            PairedPreviewReader::new(&sequence, PreviewAcceleration::Software).is_ok(),
            allowed
        );
    }
}

#[test]
fn ambiguous_packed_geometry_and_legacy_metadata_mismatch_fail_before_output() {
    let directory = tempfile::tempdir().unwrap();
    let inputs = fixture(
        directory.path(),
        "Insta360 ONE X2",
        41,
        3,
        Layout::Packed,
        12,
        "0",
        false,
    );
    let sequence = RecordingSequence::single(inputs.clone()).unwrap();
    for mutation in 0..7 {
        let mut invalid = sequence.clone();
        let metadata = &mut invalid.chapters[0].inspection.metadata;
        match mutation {
            0 => metadata.file_category = None,
            1 => metadata.file_rotation = None,
            2 => metadata.file_rotation = Some(insta360_rs::container::FileRotation::Degrees90),
            3 => metadata.stream_type = None,
            4 => metadata.offsets.clear(),
            5 => {
                metadata.offsets[0].value =
                    metadata.offsets[0].value.replacen("_32_32_", "_96_32_", 1)
            }
            _ => invalid.chapters[0].inspection.video_tracks[0].width = 126,
        }
        assert!(
            PairedReader::open(&invalid, Duration::ZERO).is_err(),
            "mutation {mutation}"
        );
        assert!(PairedPreviewReader::new(&invalid, PreviewAcceleration::Software).is_err());
    }
    let renamed = directory.path().join("unknown.insv");
    fs::copy(&inputs.paths()[0], &renamed).unwrap();
    let unknown = RecordingSequence::single(InputSet::new(vec![renamed]).unwrap()).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let mut reader = PairedReader::open(&unknown, Duration::ZERO).unwrap();
    assert_lens_colors(&reader.next_pair(&cancel).unwrap().unwrap());
    let mut preview = PairedPreviewReader::new(&unknown, PreviewAcceleration::Software).unwrap();
    assert_lens_colors(&preview.frame_at(Duration::ZERO, cancel).unwrap());

    let other = tempfile::tempdir().unwrap();
    let pair = fixture(
        other.path(),
        "Insta360 ONE X2",
        41,
        3,
        Layout::Legacy,
        12,
        "0",
        false,
    );
    let secondary = &pair.paths()[1];
    // Append a new, independently well-formed trailer with a different camera.
    OpenOptions::new()
        .append(true)
        .open(secondary)
        .unwrap()
        .write_all(&trailer("Insta360 X3", 70, 3, Layout::Legacy))
        .unwrap();
    assert!(RecordingSequence::single(pair).is_err());
}

#[test]
fn studio_modes_fail_before_creating_a_renderer_or_export_job() {
    let directory = tempfile::tempdir().unwrap();
    let inputs = fixture(
        directory.path(),
        "Insta360 X4 Air",
        131,
        6,
        Layout::Tracks,
        12,
        "0",
        false,
    );
    let sequence = RecordingSequence::single(inputs.clone()).unwrap();
    for stabilization in [
        Stabilization::StudioFlowState,
        Stabilization::StudioDirectionLock,
    ] {
        let config = StitchConfig {
            stabilization,
            ..config()
        };
        assert!(matches!(
            Exporter::new(inputs.clone(), config.clone()),
            Err(insta360_rs::Error::MissingCapability(_))
        ));
        assert!(matches!(
            insta360_rs::media::RecordingFrameRenderer::new(sequence.clone(), config),
            Err(insta360_rs::Error::MissingCapability(_))
        ));
    }
}

#[test]
fn expanded_cameras_do_not_inherit_x5_motion_or_unknown_single_lens_layouts() {
    let directory = tempfile::tempdir().unwrap();
    let inputs = fixture(
        directory.path(),
        "Insta360 ONE X2",
        41,
        3,
        Layout::Legacy,
        12,
        "0",
        false,
    );
    let mut unsupported_motion = config();
    unsupported_motion.stabilization = Stabilization::DirectionLock;
    let exporter = Exporter::new(inputs.clone(), unsupported_motion).unwrap();
    assert!(exporter
        .preflight_video(&VideoExportOptions::default())
        .is_err());
    let image_dir = directory.path().join("bad-motion");
    assert!(exporter
        .export_frames(
            &image_dir,
            FrameSelection::Indices(vec![0]),
            ImageExportOptions::default()
        )
        .wait()
        .is_err());
    assert!(!image_dir.exists());
    let single =
        RecordingSequence::single(InputSet::new(vec![inputs.paths()[0].clone()]).unwrap()).unwrap();
    assert!(PairedReader::open(&single, Duration::ZERO).is_err());
}

#[test]
fn long_legacy_sources_keep_advancing_with_bounded_queues_and_recover_after_cancellation() {
    let directory = tempfile::tempdir().unwrap();
    let inputs = fixture(
        directory.path(),
        "Insta360 ONE X2",
        41,
        3,
        Layout::Legacy,
        4096,
        "0",
        false,
    );
    let sequence = RecordingSequence::single(inputs).unwrap();
    let mut reader = PairedReader::open(&sequence, Duration::ZERO).unwrap();
    let cancel = AtomicBool::new(false);
    let mut count = 0;
    while let Some(pair) = reader.next_pair(&cancel).unwrap() {
        assert_lens_colors(&pair);
        count += 1;
        if count % 127 == 0 {
            cancel.store(true, Ordering::Relaxed);
            assert!(matches!(
                reader.next_pair(&cancel),
                Err(insta360_rs::Error::Cancelled)
            ));
            cancel.store(false, Ordering::Relaxed);
        }
    }
    assert_eq!(count, 4096);
}

fn high_depth_source(directory: &Path, source: &Path, transfer: &str) -> InputSet {
    high_depth_with_layout(directory, source, transfer, "yuv420p10le", 0)
}

fn high_depth_with_layout(
    directory: &Path,
    source: &Path,
    transfer: &str,
    pixel: &str,
    chroma: u8,
) -> InputSet {
    let output = directory.join(format!("VID_{transfer}_{pixel}_{chroma}_00_002.insv"));
    let transfer_id = match transfer {
        "smpte2084" => 16,
        "arib-std-b67" => 18,
        _ => 1,
    };
    let x265 = format!(
        "pools=1:frame-threads=1:log-level=error:colorprim=1:transfer={transfer_id}:colormatrix=1:chromaloc={chroma}"
    );
    let mut command = Command::new("ffmpeg");
    command
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(source)
        .args([
            "-map",
            "0:v:0",
            "-c:v",
            "libx265",
            "-threads",
            "1",
            "-x265-params",
            &x265,
            "-pix_fmt",
            pixel,
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            transfer,
            "-color_range",
            "tv",
            "-f",
            "mp4",
        ])
        .arg(&output);
    run(&mut command);
    OpenOptions::new()
        .append(true)
        .open(&output)
        .unwrap()
        .write_all(&trailer("Insta360 ONE X2", 41, 3, Layout::Packed))
        .unwrap();
    InputSet::new(vec![output]).unwrap()
}

#[test]
fn packed_ten_bit_sdr_retains_native_samples_and_exports_explicit_eight_bit_output() {
    let directory = tempfile::tempdir().unwrap();
    let original = fixture(
        directory.path(),
        "Insta360 ONE X2",
        41,
        3,
        Layout::Packed,
        6,
        "0",
        false,
    );
    let input = high_depth_source(directory.path(), &original.paths()[0], "bt709");
    let sequence = RecordingSequence::single(input.clone()).unwrap();
    let pair = PairedReader::open(&sequence, Duration::ZERO)
        .unwrap()
        .next_pair(&AtomicBool::new(false))
        .unwrap()
        .unwrap();
    let reference = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(&input.paths()[0])
        .args([
            "-frames:v",
            "1",
            "-pix_fmt",
            "yuv420p10le",
            "-f",
            "rawvideo",
            "-",
        ])
        .output()
        .unwrap();
    assert!(reference.status.success());
    for (frame, offset) in [(&pair.a, 0), (&pair.b, 64 * 2)] {
        assert_eq!(frame.format(), ffmpeg_next::format::Pixel::YUV420P10LE);
        let sample = u16::from_le_bytes([frame.data(0)[0], frame.data(0)[1]]);
        let expected = u16::from_le_bytes([reference.stdout[offset], reference.stdout[offset + 1]]);
        assert_eq!(
            sample, expected,
            "owning packed halves preserve original 10-bit values"
        );
    }
    let exporter = Exporter::new(input, config()).unwrap();
    let images = exporter
        .export_frames(
            directory.path().join("sdr"),
            FrameSelection::Indices(vec![0]),
            ImageExportOptions::default(),
        )
        .wait()
        .unwrap();
    let image = image::open(&images.outputs[0]).unwrap();
    assert_eq!(image.color(), image::ColorType::Rgb8);
    let video = directory.path().join("sdr.mp4");
    exporter
        .export_video(
            &video,
            VideoExportOptions {
                bit_depth: insta360_rs::VideoBitDepth::Eight,
                audio: AudioPolicy::Drop,
                acceleration: MediaAcceleration::Software,
                ..VideoExportOptions::default()
            },
        )
        .wait()
        .unwrap();
    let mut input = ffmpeg_next::format::input(&video).unwrap();
    let stream = input
        .streams()
        .best(ffmpeg_next::media::Type::Video)
        .unwrap();
    let index = stream.index();
    let mut decoder = ffmpeg_next::codec::context::Context::from_parameters(stream.parameters())
        .unwrap()
        .decoder()
        .video()
        .unwrap();
    for (stream, packet) in input.packets() {
        if stream.index() != index {
            continue;
        }
        decoder.send_packet(&packet).unwrap();
        let mut frame = ffmpeg_next::frame::Video::empty();
        if decoder.receive_frame(&mut frame).is_ok() {
            assert_eq!(frame.format(), ffmpeg_next::format::Pixel::YUV420P);
            return;
        }
    }
    decoder.send_eof().unwrap();
    let mut frame = ffmpeg_next::frame::Video::empty();
    decoder.receive_frame(&mut frame).unwrap();
    assert_eq!(frame.format(), ffmpeg_next::format::Pixel::YUV420P);
}

#[test]
fn ten_bit_video_preflight_rejects_upconversion_and_reports_downconversion() {
    use insta360_rs::VideoBitDepth;
    let dir = tempfile::tempdir().unwrap();
    let source = fixture(
        dir.path(),
        "Insta360 ONE X2",
        41,
        3,
        Layout::Packed,
        6,
        "0",
        false,
    );
    let native = high_depth_source(dir.path(), &source.paths()[0], "bt709");
    let eight = Exporter::new(source, config()).unwrap();
    let auto = VideoExportOptions {
        audio: AudioPolicy::Drop,
        ..Default::default()
    };
    let ten = VideoExportOptions {
        bit_depth: VideoBitDepth::Ten,
        ..auto.clone()
    };
    assert!(matches!(
        eight.preflight_video_with_cancel(&auto, &std::sync::atomic::AtomicBool::new(true)),
        Err(insta360_rs::Error::Cancelled)
    ));
    assert_eq!(
        eight.preflight_video(&auto).unwrap().bit_depth,
        VideoBitDepth::Eight
    );
    assert!(eight
        .preflight_video(&ten)
        .unwrap_err()
        .to_string()
        .contains("native 10-bit"));
    for (color_plus, deflicker) in [(true, false), (false, true)] {
        let effects = Exporter::new(
            native.clone(),
            StitchConfig {
                color_plus,
                deflicker,
                ..config()
            },
        )
        .unwrap();
        assert!(effects
            .preflight_video(&ten)
            .unwrap_err()
            .to_string()
            .contains("incompatible"));
    }
    let sequence = RecordingSequence::single(native.clone()).unwrap();
    let exporter = Exporter::new(native, config()).unwrap();
    let report = exporter.preflight_video(&auto).unwrap();
    let (planned, _) =
        insta360_rs::media::inspect_video_bit_depth(&sequence, &config(), VideoBitDepth::Auto)
            .unwrap();
    assert_eq!(planned, report.bit_depth);
    let rgb8 = StitchConfig {
        deflicker: true,
        ..config()
    };
    let (planned, warnings) =
        insta360_rs::media::inspect_video_bit_depth(&sequence, &rgb8, VideoBitDepth::Auto).unwrap();
    assert_eq!(planned, VideoBitDepth::Eight);
    assert!(warnings.iter().any(|message| message.contains("deflicker")));
    assert!(
        insta360_rs::media::inspect_video_bit_depth(&sequence, &rgb8, VideoBitDepth::Ten).is_err()
    );
    if report.bit_depth == VideoBitDepth::Eight {
        assert!(report
            .warnings
            .iter()
            .any(|message| message.contains("Main 10")));
        assert!(exporter
            .preflight_video(&ten)
            .unwrap_err()
            .to_string()
            .contains("Main 10"));
        return;
    }
    assert_eq!(
        exporter.preflight_video(&ten).unwrap().bit_depth,
        VideoBitDepth::Ten
    );
    // A registered hardware encoder can be unavailable on this machine. Auto
    // must still publish a valid video, and Ten must never silently downgrade.
    let automatic = exporter
        .export_video(dir.path().join("auto.mp4"), auto)
        .wait()
        .unwrap();
    let video = dir.path().join("main10.mp4");
    let strict = exporter.export_video(&video, ten).wait();
    if automatic.video_bit_depth == Some(VideoBitDepth::Eight) {
        assert!(strict
            .unwrap_err()
            .to_string()
            .contains("opening every eligible HEVC encoder failed"));
        assert!(!video.exists());
        return;
    }
    assert_eq!(automatic.video_bit_depth, Some(VideoBitDepth::Ten));
    assert_eq!(strict.unwrap().video_bit_depth, Some(VideoBitDepth::Ten));
    let input = ffmpeg_next::format::input(&video).unwrap();
    let stream = input
        .streams()
        .best(ffmpeg_next::media::Type::Video)
        .unwrap();
    let decoder = ffmpeg_next::codec::context::Context::from_parameters(stream.parameters())
        .unwrap()
        .decoder()
        .video()
        .unwrap();
    assert_eq!(decoder.format(), ffmpeg_next::format::Pixel::YUV420P10LE);
}

fn split_lens_fixture(directory: &Path) -> impl Fn(&str, u32, [&[u8]; 2]) -> RecordingSequence {
    split_lens_fixture_with_records(directory, &[])
}

fn split_lens_fixture_with_records<'a>(
    directory: &Path,
    telemetry: &'a [(u8, &'a [u8])],
) -> impl Fn(&str, u32, [&[u8]; 2]) -> RecordingSequence + 'a {
    let inputs = fixture(
        directory,
        "Insta360 X5",
        113,
        6,
        Layout::Legacy,
        6,
        "0",
        false,
    );
    let tail_len = trailer("Insta360 X5", 113, 6, Layout::Legacy).len() as u64;
    let sizes: Vec<_> = inputs
        .paths()
        .iter()
        .map(|path| fs::metadata(path).unwrap().len() - tail_len)
        .collect();
    move |camera: &str, lens, fields: [&[u8]; 2]| {
        for ((path, size), extra) in inputs.paths().iter().zip(&sizes).zip(fields) {
            replace_trailer(
                path,
                *size,
                &trailer_with_records(camera, lens, 6, Layout::Legacy, extra, telemetry),
            );
        }
        RecordingSequence::single(inputs.clone()).unwrap()
    }
}

#[test]
fn paired_cooling_selection_uses_both_lenses_and_only_supported_cameras() {
    use insta360_rs::media::resolve_chapter_calibration;
    let dir = tempfile::tempdir().unwrap();
    let replace = split_lens_fixture(dir.path());
    let resolve = |camera: &str, lens, fields: [&[u8]; 2]| {
        let sequence = replace(camera, lens, fields);
        resolve_chapter_calibration(&sequence.chapters[0], &config(), &AtomicBool::new(false))
            .map(|calibration| calibration.optical_resolution.unwrap().cooling_shell)
    };
    let on: &[u8] = &[0xc8, 6, 2];
    let off: &[u8] = &[0xc8, 6, 3];
    let automatic_on: &[u8] = &[0xc8, 6, 1, 0xd0, 6, 1];
    let automatic_off: &[u8] = &[0xc8, 6, 1, 0xd0, 6, 2];
    let malformed_selection: &[u8] = &[0xca, 6, 1, 2];
    let malformed_auto: &[u8] = &[0xc8, 6, 1, 0xd2, 6, 1, 1];
    for (camera, lens) in [("Insta360 X4", 71), ("Insta360 X5", 113)] {
        for fields in [
            [on, &[]],
            [&[], on],
            [on, on],
            [on, automatic_off],
            [&[0xc8, 6, 2, 0xd2, 6, 1, 1], &[]],
            [&[], automatic_on],
        ] {
            assert!(
                resolve(camera, lens, fields).unwrap(),
                "{camera} {fields:?}"
            );
        }
        assert!(!resolve(camera, lens, [automatic_on, off]).unwrap());
        for fields in [[malformed_selection, &[]], [&[], malformed_auto]] {
            assert!(resolve(camera, lens, fields)
                .unwrap_err()
                .to_string()
                .contains("cooling shell"));
        }
        for fields in [[on, off], [off, on], [automatic_off, automatic_on]] {
            assert!(resolve(camera, lens, fields)
                .unwrap_err()
                .to_string()
                .contains("conflicting cooling shell"));
        }
    }
    for (camera, lens) in [("Insta360 X4 Air", 131), ("Insta360 X6", 193)] {
        assert!(!resolve(camera, lens, [on, on]).unwrap());
    }
}

#[test]
fn split_automatic_optics_consider_both_lenses_without_overriding_recorded_choices() {
    use insta360_rs::media::resolve_chapter_calibration;
    let dir = tempfile::tempdir().unwrap();
    let replace = split_lens_fixture(dir.path());
    let auto: &[u8] = &[0xa0, 4, 6];
    let bare: &[u8] = &[0xa0, 4, 0];
    let error = |fields| {
        let sequence = replace("X5", 113, fields);
        resolve_chapter_calibration(&sequence.chapters[0], &config(), &AtomicBool::new(false))
            .unwrap_err()
            .to_string()
    };
    // The solid red and blue test images have no reliable overlap features.
    assert!(error([auto, auto]).contains("No reliable accessory match"));
    for fields in [[auto, bare], [bare, auto]] {
        assert!(error(fields).contains("no conclusive guard result"));
    }
}

#[test]
fn camera_aliases_keep_unrecognized_letters_and_digits_out_of_known_profiles() {
    use insta360_rs::calibration::OffsetSource::Current;
    use insta360_rs::container::decode_metadata_record;
    use insta360_rs::motion::profile::CameraMotionProfile;
    use insta360_rs::profile::inspection_camera;
    use insta360_rs::{CalibrationResolver, CameraModel, OpticalConfig};

    let resolver = CalibrationResolver::default();
    for (name, lens) in [
        ("Insta360 X4 Ａｉｒ", 71),
        ("A٣3", 113),
        ("X6水", 193),
        ("Nano水", 113),
    ] {
        let mut wire = motion_fields(4, Some(10.0));
        bytes(&mut wire, 2, name.as_bytes());
        let mut metadata = decode_metadata_record(&wire).unwrap();
        assert!(
            CameraMotionProfile::from_metadata(&metadata).is_ok(),
            "{name}"
        );
        assert!(metadata.camera_profile().is_none(), "{name}");
        assert!(inspection_camera(&metadata).is_none(), "{name}");
        bytes(&mut wire, 111, offset(lens, 6).as_bytes());
        metadata = decode_metadata_record(&wire).unwrap();
        assert!(
            CameraMotionProfile::from_metadata(&metadata).is_ok(),
            "{name}"
        );
        let resolved = resolver.resolve_metadata(&metadata, &OpticalConfig::default(), Current);
        if lens == 71 {
            // X3 and X4 require different masks for this shared source.
            assert!(matches!(
                resolved,
                Err(insta360_rs::Error::MissingCalibration(_))
            ));
        } else {
            let calibration = resolved.unwrap();
            calibration.validate_for_stitching().unwrap();
            assert_eq!(
                calibration.camera_model,
                Some(CameraModel::Unknown(name.into()))
            );
        }
    }
    let mut wire = Vec::new();
    bytes(&mut wire, 2, "Insta360™\u{a0}X4–Air".as_bytes());
    let metadata = decode_metadata_record(&wire).unwrap();
    assert_eq!(
        metadata.camera_profile().unwrap().camera,
        CameraModel::X4Air
    );
}

#[test]
fn malformed_camera_cannot_inherit_a_unique_lens_profile() {
    use insta360_rs::calibration::OffsetSource::Current;
    use insta360_rs::container::decode_metadata_record;
    use insta360_rs::{CalibrationResolver, CameraModel, Environment, Housing, OpticalConfig};

    let resolver = CalibrationResolver::default();
    let explicit = OpticalConfig::new(Housing::None, Environment::Air);
    for (field, supported) in [
        (&[][..], true),
        (&[18, 0], true),
        (b"\x12\x02A3", true),
        (b"\x12\x03XYZ", true),
        (b"\x12\x03A3\xff", false),
        (&[16, 1], false),
    ] {
        let mut wire = field.to_vec();
        bytes(&mut wire, 111, offset(113, 6).as_bytes());
        let metadata = decode_metadata_record(&wire).unwrap();
        let report = resolver.inspect_metadata_optics(&metadata, Current);
        assert_eq!(report.encoded_lens_id, Some(113));
        for selection in [OpticalConfig::default(), explicit] {
            let value = resolver.resolve_metadata(&metadata, &selection, Current);
            if supported {
                let expected = if metadata.camera_name.as_deref() == Some("XYZ") {
                    CameraModel::Unknown("XYZ".into())
                } else {
                    CameraModel::X5
                };
                assert_eq!(value.unwrap().camera_model, Some(expected));
            } else {
                assert!(
                    matches!(value, Err(insta360_rs::Error::UnsupportedCamera(_))),
                    "{field:?}"
                );
            }
        }
        assert_eq!(report.ambiguity.is_none(), supported, "{field:?}");
    }

    // A split recording can have a malformed camera field in just one
    // original. Keep both physical streams and the undecoded bytes available.
    let dir = tempfile::tempdir().unwrap();
    let replace = split_lens_fixture(dir.path());
    for index in 0..2 {
        let mut fields: [&[u8]; 2] = [&[], &[]];
        fields[index] = b"\x12\x03A3\xff";
        let sequence = replace("", 113, fields);
        let chapter = &sequence.chapters[0];
        let mut reader =
            insta360_rs::InsvReader::new(chapter.inputs.open_file(index).unwrap()).unwrap();
        let raw = reader.metadata().unwrap();
        assert!(raw.unknown_fields.iter().any(|f| f.number == 2));
        let media = insta360_rs::MediaSource::open(chapter.inputs.clone()).unwrap();
        let streams = media.video_streams().collect::<Vec<_>>();
        assert_eq!(streams.len(), 2);
        for stream in streams {
            assert!(stream
                .open_packets()
                .unwrap()
                .read_packet()
                .unwrap()
                .is_some());
        }
        assert!(matches!(
            resolver.resolve_metadata(&chapter.inspection.metadata, &explicit, Current),
            Err(insta360_rs::Error::UnsupportedCamera(_))
        ));
    }
}

#[test]
fn duplicate_factory_offsets_cannot_select_a_calibration_by_sort_order() {
    use insta360_rs::calibration::OffsetSource::{Current, Original};
    use insta360_rs::container::decode_metadata_record;
    use insta360_rs::{CalibrationResolver, OpticalConfig};

    let resolver = CalibrationResolver::default();
    let first = offset(113, 6);
    let second = first.replacen("_26_", "_27_", 1);
    for (tag, source, other_tag, independent) in
        [(111, Current, 112, Original), (112, Original, 111, Current)]
    {
        for (a, b) in [(&first, &first), (&first, &second), (&second, &first)] {
            let mut wire = Vec::new();
            bytes(&mut wire, 2, b"Insta360 X5");
            // Other usable generations must neither conflict with V6 nor mask a V6 conflict.
            for v3_tag in [54, 56] {
                bytes(&mut wire, v3_tag, offset(113, 3).as_bytes());
            }
            bytes(&mut wire, tag, a.as_bytes());
            bytes(&mut wire, tag, b.as_bytes());
            bytes(&mut wire, other_tag, first.as_bytes());
            let metadata = decode_metadata_record(&wire).unwrap();
            let resolve =
                |source| resolver.resolve_metadata(&metadata, &OpticalConfig::default(), source);
            assert_eq!(resolve(independent).unwrap().raw_offset, first);
            if a == b {
                assert_eq!(resolve(source).unwrap().raw_offset, first);
                // A repeated wire value of the wrong type is still evidence of a conflict.
                integer(&mut wire, tag, 0);
                let malformed = decode_metadata_record(&wire).unwrap();
                assert!(resolver
                    .resolve_metadata(&malformed, &OpticalConfig::default(), source)
                    .is_err());
                assert!(resolver
                    .resolve_metadata(&malformed, &OpticalConfig::default(), independent)
                    .is_ok());
            } else {
                assert!(resolve(source)
                    .unwrap_err()
                    .to_string()
                    .contains("conflicting"));
                let report = resolver.inspect_metadata_optics(&metadata, source);
                assert!(report.ambiguity.is_some());
                assert!(report.encoded_lens_id.is_none());
            }
        }
    }
}

#[test]
fn split_lens_clock_requires_one_presentation_mapping() {
    let dir = tempfile::tempdir().unwrap();
    let replace = split_lens_fixture(dir.path());
    for (primary, secondary, supported) in [
        (1, 2, false),
        (2, 1, false),
        (1, 3, false),
        (3, 1, false),
        (1, 0, true),
        (0, 1, true),
        (2, 2, true),
    ] {
        let mut a = Vec::new();
        let mut b = Vec::new();
        integer(&mut a, 64, primary);
        integer(&mut b, 64, secondary);
        let sequence = replace("Insta360 X5", 113, [&a, &b]);
        assert_eq!(
            sequence.chapters[0].inspection.supports_realtime_clock(),
            supported,
            "primary {primary}, companion {secondary}"
        );
        assert!(PairedReader::open(&sequence, Duration::ZERO)
            .unwrap()
            .next_pair(&AtomicBool::new(false))
            .unwrap()
            .is_some());
        if primary <= 2 {
            let omitted = replace("Insta360 X5", 113, [&a, &[]]);
            assert!(omitted.chapters[0].inspection.supports_realtime_clock());
        }
    }
}

#[test]
fn split_lens_clock_compares_original_and_final_rates_across_files() {
    let dir = tempfile::tempdir().unwrap();
    let replace = split_lens_fixture(dir.path());
    let mut original = Vec::new();
    bytes(&mut original, 195, &[8, 60, 16, 1]);
    for (denominator, supported) in [(4, false), (2, true)] {
        let mut final_rate = Vec::new();
        bytes(&mut final_rate, 196, &[8, 120, 16, denominator]);
        for fields in [
            [&original[..], &final_rate[..]],
            [&final_rate, &original],
            [&[], &original],
            [&final_rate, &[]],
        ] {
            let sequence = replace("Insta360 X5", 113, fields);
            let inspection = &sequence.chapters[0].inspection;
            let allowed = supported || fields.iter().any(|field| field.is_empty());
            assert_eq!(inspection.supports_realtime_clock(), allowed);
            assert_eq!(inspection.metadata.requires_rate_mapping(), !allowed);
        }
    }
}

fn motion_fields(offset_version: u64, readout_ms: Option<f64>) -> Vec<u8> {
    let mut data = Vec::new();
    integer(&mut data, 62, 1);
    integer(&mut data, 136, offset_version);
    bytes(&mut data, 65, &[8, 32, 16, 0xd0, 15]);
    bytes(&mut data, 27, &[8, 64, 16, 64, 24, 64, 32, 64]);
    if let Some(readout) = readout_ms {
        varint(&mut data, 25 * 8 + 1);
        data.extend(readout.to_le_bytes());
    }
    data
}

fn split_motion_records() -> (Vec<u8>, Vec<u8>) {
    let mut gyro = Vec::new();
    for timestamp in (1_000_000_i64..=1_900_000).step_by(1000) {
        gyro.extend(timestamp.to_le_bytes());
        for value in [1024, 0, 0, 0, 0, 0] {
            gyro.extend(((32768 + value) as u16).to_le_bytes());
        }
    }
    let mut exposures = Vec::new();
    for timestamp in (1_100_000_i64..=1_700_000).step_by(100_000) {
        exposures.extend(timestamp.to_le_bytes());
        exposures.extend(0.01_f64.to_le_bytes());
    }
    (gyro, exposures)
}

#[test]
fn automatic_readout_distinguishes_missing_and_malformed_companion_durations() {
    use insta360_rs::media::inspect_motion_support;

    let dir = tempfile::tempdir().unwrap();
    let (gyro, exposures) = split_motion_records();
    let records = [(3, gyro.as_slice()), (4, exposures.as_slice())];
    let replace = split_lens_fixture_with_records(dir.path(), &records);
    for (primary, secondary, auto, required) in [
        (Some(10.0), None, true, true),
        (Some(10.0), Some(12.0), true, false),
        (None, None, true, false),
        (Some(10.0), Some(f64::NAN), false, false),
        (None, Some(-1.0), false, false),
    ] {
        let mut a = motion_fields(4, primary);
        integer(&mut a, 24, 1_100_000);
        let b = motion_fields(4, secondary);
        let sequence = replace("Insta360 X5", 113, [&a, &b]);
        let support = inspect_motion_support(&sequence, &AtomicBool::new(false)).unwrap();
        assert_eq!(support.stabilization_error, None);
        assert_eq!(support.rolling_shutter_error.is_none(), required);
        assert_eq!(
            support.automatic_readout_error.is_none(),
            auto,
            "{secondary:?}"
        );
    }
}

#[test]
fn split_malformed_readout_keeps_global_motion_and_exposure_observations() {
    use insta360_rs::media::{
        inspect_motion_support, ChapterMotionMetadata, RecordingFrameRenderer,
    };

    let dir = tempfile::tempdir().unwrap();
    let (gyro, exposures) = split_motion_records();
    let records = [(3, gyro.as_slice()), (4, exposures.as_slice())];
    let replace = split_lens_fixture_with_records(dir.path(), &records);
    let mut valid = motion_fields(4, Some(10.0));
    integer(&mut valid, 24, 1_100_000);
    let cancel = AtomicBool::new(false);
    let mut wrong_wire = motion_fields(4, None);
    integer(&mut wrong_wire, 25, 10);
    for mut bad in [
        motion_fields(4, Some(1e36)),
        motion_fields(4, Some(f64::NAN)),
        motion_fields(4, Some(-1.0)),
        wrong_wire,
    ] {
        integer(&mut bad, 24, 1_100_000);
        for fields in [[&valid[..], &bad[..]], [&bad, &valid]] {
            let sequence = replace("Insta360 X5", 113, fields);
            let support = inspect_motion_support(&sequence, &cancel).unwrap();
            assert_eq!(support.stabilization_error, None);
            assert!(support.automatic_readout_error.is_some());
            assert!(support.rolling_shutter_error.is_some());
            let motion = ChapterMotionMetadata::open(&sequence.chapters[0], None).unwrap();
            assert!(motion.readout_for_lens(0).is_none());
            assert_eq!(
                motion.observation(0, 0).unwrap().exposure_timestamp_us,
                "1100000"
            );
            let settings = StitchConfig {
                stabilization: Stabilization::DirectionLock,
                rolling_shutter: RollingShutterCorrection::Off,
                ..config()
            };
            RecordingFrameRenderer::preflight(&sequence, &settings, None, &cancel).unwrap();
        }
    }
    // A damaged camera clock still prevents global motion on either lens.
    let mut broken_clock = valid.clone();
    bytes(&mut broken_clock, 28, &[0]);
    for fields in [[&valid[..], &broken_clock[..]], [&broken_clock, &valid]] {
        let sequence = replace("Insta360 X5", 113, fields);
        let support = inspect_motion_support(&sequence, &cancel).unwrap();
        assert!(support.stabilization_error.is_some());
        assert!(ChapterMotionMetadata::open(&sequence.chapters[0], None).is_err());
    }
}

#[test]
fn split_readout_requires_identity_transforms_on_both_lenses() {
    use insta360_rs::media::{
        inspect_motion_support, ChapterMotionMetadata, RecordingFrameRenderer,
    };

    let dir = tempfile::tempdir().unwrap();
    let (gyro, exposures) = split_motion_records();
    let records = [(3, gyro.as_slice()), (4, exposures.as_slice())];
    let replace = split_lens_fixture_with_records(dir.path(), &records);
    let mut fields = motion_fields(4, Some(10.0));
    integer(&mut fields, 24, 1_100_000);
    let original = replace("Insta360 X5", 113, [&fields, &fields]);
    let paths = original.chapters[0].inputs.paths();
    let cancel = AtomicBool::new(false);
    let support = inspect_motion_support(&original, &cancel).unwrap();
    assert_eq!(support.rolling_shutter_error, None);
    for (index, path) in paths.iter().enumerate() {
        let data = fs::read(path).unwrap();
        let mut transformed = data.clone();
        // The generated file contains just one video track with a v0 tkhd.
        let payload = data.windows(4).position(|b| b == b"tkhd").unwrap() + 4;
        assert_eq!(data[payload], 0);
        let matrix = &mut transformed[payload + 40..payload + 44];
        assert_eq!(matrix, 65_536i32.to_be_bytes());
        matrix.copy_from_slice(&(-65_536i32).to_be_bytes());
        fs::write(path, transformed).unwrap();
        let sequence = RecordingSequence::single(InputSet::new(paths.to_vec()).unwrap()).unwrap();
        let support = inspect_motion_support(&sequence, &cancel).unwrap();
        assert_eq!(support.stabilization_error, None);
        assert_eq!(support.automatic_readout_error, None);
        assert!(
            support
                .rolling_shutter_error
                .as_deref()
                .is_some_and(|e| e.contains("identity track transforms")),
            "transformed lens {index}: {support:?}"
        );
        let motion = ChapterMotionMetadata::open(&sequence.chapters[0], None).unwrap();
        assert_eq!(motion.readout_for_lens(0).is_some(), index == 1);
        assert!(motion.readout_for_lens(1).is_none());
        for policy in [
            RollingShutterCorrection::Required,
            RollingShutterCorrection::Auto,
            RollingShutterCorrection::Off,
        ] {
            let settings = StitchConfig {
                stabilization: Stabilization::DirectionLock,
                rolling_shutter: policy,
                ..config()
            };
            let result = RecordingFrameRenderer::preflight(&sequence, &settings, None, &cancel);
            if policy == RollingShutterCorrection::Required {
                assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains("identity track transforms"));
            } else {
                assert_eq!(
                    result.unwrap()[0]
                        .warnings
                        .iter()
                        .any(|w| w.contains("identity track transforms")),
                    policy == RollingShutterCorrection::Auto
                );
            }
        }
        let mut reader = PairedReader::open(&sequence, Duration::ZERO).unwrap();
        assert_lens_colors(&reader.next_pair(&cancel).unwrap().unwrap());
        fs::write(path, data).unwrap();
    }
}

#[test]
fn split_lens_motion_keeps_matching_exposure_clocks_through_gyro_decode() {
    use insta360_rs::media::{
        inspect_motion_support, ChapterMotionMetadata, RecordingFrameRenderer,
    };
    let dir = tempfile::tempdir().unwrap();
    let (gyro, exposures) = split_motion_records();
    let records = [(3, gyro.as_slice()), (4, exposures.as_slice())];
    let replace = split_lens_fixture_with_records(dir.path(), &records);
    let fields = |mapping| {
        let mut fields = motion_fields(4, Some(10.0));
        integer(&mut fields, 24, 1_100_000);
        varint(&mut fields, 28 * 8 + 1);
        fields.extend(2.0_f64.to_le_bytes());
        integer(&mut fields, 29, 1);
        // A multi-track order hint cannot exchange two physical files.
        integer(&mut fields, 80, 1);
        if let Some(value) = mapping {
            integer(&mut fields, 64, value);
        }
        fields
    };
    for (a, b) in [(2, None), (1, Some(0)), (2, Some(2)), (2, Some(1))] {
        let sequence = replace("Insta360 X5", 113, [&fields(Some(a)), &fields(b)]);
        let chapter = &sequence.chapters[0];
        let cancel = AtomicBool::new(false);
        let support = inspect_motion_support(&sequence, &cancel).unwrap();
        let motion = ChapterMotionMetadata::open(chapter, None);
        if a == 2 && b == Some(1) {
            assert!(support.stabilization_error.is_some());
            assert!(motion.is_err());
            continue;
        }
        assert!(
            support.stabilization_error.is_none(),
            "clocks {a} {b:?}: {:?}",
            support.stabilization_error
        );
        let motion = motion.unwrap();
        // The second frame is at 1/12 s, but the second exposure is at 100 ms.
        // Preserve the recorded mapper through the camera-relative IMU decode.
        assert_eq!(
            motion.capture_timing(0, 83_333).unwrap().exposure_record_id,
            4
        );
        let observation = motion.observation(0, 83_333).unwrap();
        assert_eq!(
            observation.exposure_timestamp_us,
            if a == 2 { "1200000" } else { "1183333" }
        );
        assert_eq!(
            observation.imu_query_time_us,
            if a == 2 { "1197000" } else { "1180333" }
        );
        assert!(motion.observation(1, 0).is_err());
        let mut reader = PairedReader::open(&sequence, Duration::from_millis(80)).unwrap();
        let pair = reader.next_pair(&cancel).unwrap().unwrap();
        assert_lens_colors(&pair);
        let mut settings = config();
        settings.stabilization = Stabilization::DirectionLock;
        let projection = settings.projection.unwrap();
        let mut renderer = RecordingFrameRenderer::new(sequence, settings).unwrap();
        let frame = renderer.render_strict(&pair, projection, &cancel).unwrap();
        assert_eq!(frame.frame.as_rgb8().len(), 128 * 64 * 3);
    }
}

#[test]
fn split_lens_motion_rejects_unsupported_capture_versions_on_either_lens() {
    use insta360_rs::motion::profile::CameraMotionProfile;

    let dir = tempfile::tempdir().unwrap();
    let replace = split_lens_fixture(dir.path());
    let valid = motion_fields(4, Some(10.0));
    for version in [5, 99, (1 << 32) + 4] {
        let invalid = motion_fields(version, Some(10.0));
        for fields in [[&valid[..], &invalid[..]], [&invalid, &valid]] {
            let sequence = replace("Insta360 X5", 113, fields);
            let meta = &sequence.chapters[0].inspection.metadata;
            assert!(
                CameraMotionProfile::from_metadata(meta).is_err(),
                "unqualified capture version {version} on either lens"
            );
            assert!(PairedReader::open(&sequence, Duration::ZERO)
                .unwrap()
                .next_pair(&AtomicBool::new(false))
                .unwrap()
                .is_some());
        }
    }
}

#[test]
fn split_lens_motion_rejects_incompatible_readout_without_disabling_global_motion() {
    use insta360_rs::motion::profile::CameraMotionProfile;

    let dir = tempfile::tempdir().unwrap();
    let replace = split_lens_fixture(dir.path());
    let valid = motion_fields(4, Some(10.0));
    let other = motion_fields(4, Some(12.0));
    let malformed = motion_fields(4, Some(f64::NAN));
    let omitted = motion_fields(4, None);
    let matched = replace("Insta360 X5", 113, [&valid, &valid]);
    let prepared =
        CameraMotionProfile::from_metadata(&matched.chapters[0].inspection.metadata).unwrap();
    for (fields, supported) in [
        ([&valid[..], &valid[..]], true),
        ([&valid, &omitted], true),
        ([&omitted, &valid], false),
        ([&valid, &other], false),
        ([&other, &valid], false),
        ([&valid, &malformed], false),
        ([&malformed, &valid], false),
    ] {
        let sequence = replace("Insta360 X5", 113, fields);
        let meta = &sequence.chapters[0].inspection.metadata;
        let profile = CameraMotionProfile::from_metadata(meta).unwrap();
        assert_eq!(profile.readout_profile(meta).is_ok(), supported);
        assert_eq!(profile.rolling_readout_seconds().is_ok(), supported);
        assert_eq!(prepared.readout_profile(meta).is_ok(), supported);
    }
}

#[test]
fn split_lens_processing_honors_evidence_on_either_input_without_changing_the_archive() {
    use insta360_rs::media::{NativeColorProcessor, RecordingFrameRenderer};
    use insta360_rs::ColorConversion;
    let dir = tempfile::tempdir().unwrap();
    let camera = "Insta360 X5";
    let replace = split_lens_fixture(dir.path());
    let replace_trailers = |lens, fields: [&[u8]; 2]| replace(camera, lens, fields);
    let settings = StitchConfig {
        color_conversion: ColorConversion::Preserve,
        ..config()
    };
    let cancel = AtomicBool::new(false);
    let mut invalid_crop = Vec::new();
    bytes(
        &mut invalid_crop,
        27,
        &[8, 64, 16, 64, 24, 32, 32, 32, 8, 32],
    );
    let mut invalid_blend = Vec::new();
    integer(&mut invalid_blend, 128, (1 << 32) + 183);
    let mut invalid_state = Vec::new();
    integer(&mut invalid_state, 68, (1 << 32) + 10);
    let mut invalid_accessory = Vec::new();
    bytes(&mut invalid_accessory, 186, &[17]);
    let mut invalid_offset = Vec::new();
    integer(&mut invalid_offset, 111, 0);
    let mut negative = Vec::new();
    integer(&mut negative, 128, u64::MAX);
    let mut hard_seam = Vec::new();
    integer(&mut hard_seam, 128, 180);
    let mut overlap = Vec::new();
    integer(&mut overlap, 128, 183);
    let mut unspecified = Vec::new();
    integer(&mut unspecified, 128, 0);
    for fields in [
        [&hard_seam[..], &[][..]],
        [&hard_seam, &unspecified],
        [&hard_seam, &hard_seam],
    ] {
        let sequence = replace_trailers(113, fields);
        let calibration = insta360_rs::media::resolve_chapter_calibration(
            &sequence.chapters[0],
            &settings,
            &cancel,
        )
        .unwrap();
        for geometry in calibration.lens_geometry {
            let geometry = geometry.unwrap();
            assert!(geometry.blend_angle_recorded);
            assert_eq!(geometry.blend_angle_degrees, 180.0);
        }
    }
    // No rule establishes how a second lens can override the calibrated
    // primary. A disagreement with its resolved fallback must be visible.
    let sequence = replace_trailers(113, [&[], &hard_seam]);
    assert!(insta360_rs::media::resolve_chapter_calibration(
        &sequence.chapters[0],
        &settings,
        &cancel,
    )
    .unwrap_err()
    .to_string()
    .contains("blend angle"));
    for (extra, normal, reason) in [
        (&invalid_crop[..], &[][..], "sensor crop"),
        (&invalid_accessory, &[], "lens accessory"),
        (&invalid_offset, &[], "calibration offset"),
        (&invalid_state, &[], "offset state"),
        (&[0xa0, 4, 6, 0xc2, 6, 1, 1], &[], "guard result"),
        (&invalid_blend, &[], "blend angle"),
        (&negative, &[], "blend angle"),
        (&overlap, &hard_seam, "blend angle"),
        (&[0xe8, 12, 3][..], &[][..], "tone mapper"),
        (&[0xe8, 12, 4], &[], "tone mapper"),
        (&[0xa2, 13, 4, 64, 1, 64, 3], &[], "tone mapper"),
        (&[0x80, 2, 1], &[], "projection"),
        (&[0x88, 8, 1], &[], "projection"),
        (&[0xd0, 11, 17], &[], "lens filter"),
        (
            &[0xa0, 4, 6, 0xc0, 6, 1],
            &[0xa0, 4, 6, 0xc0, 6, 2],
            "conflicting optical",
        ),
    ] {
        for side in 0..2 {
            let mut fields = [normal; 2];
            fields[side] = extra;
            let sequence = replace_trailers(113, fields);
            let meta = &sequence.chapters[0].inspection.metadata;
            if reason == "tone mapper" {
                assert!(meta.has_hdr_declaration());
                let mut native = NativeColorProcessor::new(
                    sequence.clone(),
                    ColorConversion::Preserve,
                    Default::default(),
                )
                .unwrap();
                assert!(!native.requires_processing(0).unwrap());
                assert!(PairedReader::open(&sequence, Duration::ZERO)
                    .unwrap()
                    .next_pair(&cancel)
                    .unwrap()
                    .is_some());
            } else if reason == "projection" {
                assert!(!meta.supports_ai_stitching());
                assert!(
                    PairedPreviewReader::new(&sequence, PreviewAcceleration::Software).is_err()
                );
            } else if matches!(reason, "sensor crop" | "blend angle" | "calibration offset") {
                if reason == "calibration offset" {
                    assert!(insta360_rs::motion::studio::StudioGyro::from_metadata(meta).is_err());
                }
                // Missing stitch geometry does not prevent native frame access.
                assert!(PairedReader::open(&sequence, Duration::ZERO)
                    .unwrap()
                    .next_pair(&cancel)
                    .unwrap()
                    .is_some());
            } else {
                let optics = insta360_rs::probe(&sequence.chapters[0].inputs)
                    .unwrap()
                    .optics;
                assert!(optics.detected.is_none());
                assert!(optics.ambiguity.unwrap().contains(reason));
                if matches!(reason, "offset state" | "lens accessory" | "guard result") {
                    use insta360_rs::{CalibrationResolver, Environment, Housing, OpticalConfig};
                    let explicit = OpticalConfig::new(Housing::None, Environment::Air);
                    let calibration = CalibrationResolver::default()
                        .resolve_metadata(
                            meta,
                            &explicit,
                            insta360_rs::calibration::OffsetSource::Current,
                        )
                        .unwrap();
                    assert_eq!(calibration.optical_resolution.unwrap().effective, explicit);
                    assert!(PairedReader::open(&sequence, Duration::ZERO)
                        .unwrap()
                        .next_pair(&cancel)
                        .unwrap()
                        .is_some());
                }
            }
            let error = RecordingFrameRenderer::preflight(
                &sequence,
                &settings,
                settings.projection,
                &cancel,
            )
            .unwrap_err();
            assert!(
                error.to_string().contains(reason),
                "{extra:?} on {side}: {error}"
            );
            let exporter = Exporter::from_sequence(sequence, settings.clone()).unwrap();
            let error = exporter
                .preflight_video(&VideoExportOptions::default())
                .unwrap_err();
            assert!(
                error.to_string().contains(reason),
                "{extra:?} on {side}: {error}"
            );
            let output = dir.path().join("blocked");
            assert!(exporter
                .export_frames(
                    &output,
                    FrameSelection::Indices(vec![0]),
                    ImageExportOptions::default()
                )
                .wait()
                .is_err());
            assert!(!output.exists());
        }
    }
    let fields = [
        &[0xa2, 13, 4, 64, 3, 64, 1][..],
        &[0xe8, 12, 3, 0x80, 2, 1, 0xd0, 11, 17][..],
    ];
    let sequence = replace_trailers(113, fields);
    let archive = dir.path().join("archived");
    insta360_rs::extract(&sequence.chapters[0].inputs, &archive).unwrap();
    for (input, extra) in fields.iter().enumerate() {
        assert_eq!(
            fs::read(archive.join(format!("input-{input:02}/extra-info/tail.bin"))).unwrap(),
            trailer_with_fields(camera, 113, 6, Layout::Legacy, extra)
        );
    }
    for (lens, fields) in [
        (113, [&[][..], &[0xe8, 12, 1][..]]),
        (115, [&[0xa0, 4, 8, 0xd0, 11, 17][..], &[0xa0, 4, 8][..]]),
    ] {
        let sequence = replace_trailers(lens, fields);
        RecordingFrameRenderer::preflight(&sequence, &settings, settings.projection, &cancel)
            .unwrap();
    }
}

#[test]
fn pq_hlg_and_dolby_reject_stitched_export_even_when_color_preserve_is_requested() {
    let directory = tempfile::tempdir().unwrap();
    let original = fixture(
        directory.path(),
        "Insta360 ONE X2",
        41,
        3,
        Layout::Packed,
        6,
        "0",
        false,
    );
    for transfer in ["smpte2084", "arib-std-b67", "bt709"] {
        let input = high_depth_source(directory.path(), &original.paths()[0], transfer);
        let probe = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=color_transfer",
                "-of",
                "default=nw=1",
            ])
            .arg(&input.paths()[0])
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&probe.stdout).contains(transfer),
            "{transfer}: {}",
            String::from_utf8_lossy(&probe.stdout)
        );
        if transfer == "bt709" {
            let mut mode = Vec::new();
            integer(&mut mode, 8, 3); // RecordedColorMode Dolby, independent of transfer tags.
            let mut extra = Vec::new();
            bytes(&mut extra, 212, &mode);
            OpenOptions::new()
                .append(true)
                .open(&input.paths()[0])
                .unwrap()
                .write_all(&trailer_with_fields(
                    "Insta360 ONE X2",
                    41,
                    3,
                    Layout::Packed,
                    &extra,
                ))
                .unwrap();
        }
        // Native paired access preserves HDR samples for callers; only stitched
        // RGB8/YUV4208 export requires the missing tone mapper.
        let sequence = RecordingSequence::single(input.clone()).unwrap();
        if transfer == "bt709" {
            assert_eq!(
                sequence.chapters[0].inspection.metadata.recorded_color_mode,
                Some(insta360_rs::container::RecordedColorMode::Dolby)
            );
        }
        assert!(PairedReader::open(&sequence, Duration::ZERO)
            .unwrap()
            .next_pair(&AtomicBool::new(false))
            .unwrap()
            .is_some());
        for preserve in [false, true] {
            let mut config = config();
            if preserve {
                config.color_conversion = insta360_rs::ColorConversion::Preserve;
            }
            let exporter = Exporter::new(input.clone(), config).unwrap();
            let error = exporter
                .preflight_video(&VideoExportOptions::default())
                .expect_err(transfer);
            assert!(
                error.to_string().contains("tone mapper"),
                "{transfer}: {error}"
            );
            let images = directory
                .path()
                .join(format!("{transfer}-{preserve}-images"));
            assert!(exporter
                .export_frames(
                    &images,
                    FrameSelection::Indices(vec![0]),
                    ImageExportOptions::default()
                )
                .wait()
                .is_err());
            assert!(!images.exists());
            let video = directory.path().join(format!("{transfer}-{preserve}.mp4"));
            assert!(exporter
                .export_video(&video, VideoExportOptions::default())
                .wait()
                .is_err());
            assert!(!video.exists());
        }
    }
}

#[test]
fn legacy_and_packed_chapters_keep_recording_order_preview_boundaries_and_global_video_cuts() {
    for layout in [Layout::Legacy, Layout::Packed] {
        let directory = tempfile::tempdir().unwrap();
        let mut chapters = Vec::new();
        for index in [2, 0] {
            let chapter_dir = directory.path().join(format!("part-{index}"));
            fs::create_dir(&chapter_dir).unwrap();
            let inputs = fixture(
                &chapter_dir,
                "Insta360 ONE X2",
                41,
                3,
                layout,
                12,
                "0",
                true,
            );
            let mut group = Vec::new();
            integer(&mut group, 1, 20);
            integer(&mut group, 2, index);
            bytes(&mut group, 3, b"independent-layout-sequence");
            integer(&mut group, 4, 4); // Submedia indexes may include previews.
            let mut extra = Vec::new();
            bytes(&mut extra, 26, &group);
            integer(&mut extra, 88, 2);
            for path in inputs.paths() {
                OpenOptions::new()
                    .append(true)
                    .open(path)
                    .unwrap()
                    .write_all(&trailer_with_fields(
                        "Insta360 ONE X2",
                        41,
                        3,
                        layout,
                        &extra,
                    ))
                    .unwrap();
            }
            chapters.push(inputs);
        }
        let sequence = RecordingSequence::new(chapters).unwrap();
        assert_eq!(sequence.chapters[0].group_index, Some(0));
        assert_eq!(sequence.chapters[1].group_index, Some(2));
        assert_eq!(sequence.duration, Duration::from_secs(2));
        let cancel = Arc::new(AtomicBool::new(false));
        let mut preview =
            PairedPreviewReader::new(&sequence, PreviewAcceleration::Software).unwrap();
        for _ in 0..5 {
            for (time, chapter) in [(990, 1), (0, 0), (1000, 1), (500, 0)] {
                let pair = preview
                    .frame_at(Duration::from_millis(time), cancel.clone())
                    .unwrap();
                assert_eq!(pair.chapter_index, chapter);
                assert_lens_colors(&pair);
                if time == 990 {
                    assert_eq!(pair.timestamp_micros, 1_000_000);
                }
                assert_eq!(
                    PairedReader::open_at_pair(&sequence, pair.identity())
                        .unwrap()
                        .next_pair(&cancel)
                        .unwrap()
                        .unwrap()
                        .identity(),
                    pair.identity()
                );
            }
        }
        let exporter = Exporter::from_sequence(sequence, config()).unwrap();
        let output = directory.path().join("clipped.mp4");
        let options = VideoExportOptions {
            start: Some(Duration::from_millis(950)),
            duration: Some(Duration::from_millis(150)),
            acceleration: MediaAcceleration::Software,
            ..VideoExportOptions::default()
        };
        assert_eq!(
            exporter
                .export_video(output, options)
                .wait()
                .unwrap()
                .frames_written,
            2
        );
    }
}

#[cfg(feature = "underwater-ai")]
fn restoration_exports_match_standalone_color_stage(backend: ProcessingBackend) {
    let directory = tempfile::tempdir().unwrap();
    let input_path = directory.path().join("VID_restoration_00_001.insv");
    run(Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-nostdin",
            "-f",
            "lavfi",
            "-i",
            "color=c=0x305a80:size=64x64:rate=12",
            "-f",
            "lavfi",
            "-i",
            "color=c=0x5090a0:size=64x64:rate=12",
            "-filter_complex",
            "[0:v][1:v]hstack=inputs=2[v]",
            "-map",
            "[v]",
            "-frames:v",
            "6",
            "-c:v",
            "mpeg4",
            "-q:v",
            "2",
            "-f",
            "mp4",
        ])
        .arg(&input_path));
    OpenOptions::new()
        .append(true)
        .open(&input_path)
        .unwrap()
        .write_all(&trailer("Insta360 ONE X2", 41, 3, Layout::Packed))
        .unwrap();
    let inputs = InputSet::new(vec![input_path]).unwrap();
    let mut settings = config();
    settings.backend = backend;
    let uncolored = Exporter::new(inputs.clone(), settings.clone())
        .unwrap()
        .export_frames(
            directory.path().join("original"),
            FrameSelection::Indices(vec![0, 5]),
            ImageExportOptions::default(),
        )
        .wait()
        .unwrap();
    settings.underwater_color.mode = insta360_rs::UnderwaterColorMode::Ai;
    let exporter = Exporter::new(inputs, settings.clone()).unwrap();
    let restored = exporter
        .export_frames(
            directory.path().join("restored"),
            FrameSelection::Indices(vec![0, 5]),
            ImageExportOptions::default(),
        )
        .wait()
        .unwrap();
    let mut standalone = insta360_rs::underwater::UnderwaterColorSession::prepare(
        settings.underwater_color,
        128,
        64,
        12,
        1,
        &insta360_rs::assets::BundledAssetProvider,
    )
    .unwrap();
    let mut first_frame = Vec::new();
    for (index, (original, output)) in uncolored.outputs.iter().zip(&restored.outputs).enumerate() {
        let before = image::open(original).unwrap().to_rgb8().into_raw();
        let mut expected = before.clone();
        standalone.reset();
        standalone
            .process_rgb8(&mut expected, if index == 0 { 0.0 } else { 5.0 / 12.0 })
            .unwrap();
        let actual = image::open(output).unwrap().to_rgb8().into_raw();
        assert_eq!(
            actual, expected,
            "each selected image begins with fresh restoration state"
        );
        assert_ne!(
            actual, before,
            "enabled restoration must change the fixture colors"
        );
        if index == 0 {
            first_frame = actual;
        }
    }
    assert_eq!(
        restored.optics, uncolored.optics,
        "color does not change resolved optics"
    );
    let output = directory.path().join("restored.mp4");
    let options = VideoExportOptions {
        audio: AudioPolicy::Drop,
        acceleration: MediaAcceleration::Software,
        ..VideoExportOptions::default()
    };
    exporter.preflight_video(&options).unwrap();
    let video = exporter.export_video(&output, options).wait().unwrap();
    assert_eq!(video.frames_written, 6);
    assert_eq!(video.optics, restored.optics);
    let reference = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(&output)
        .args(["-frames:v", "1", "-pix_fmt", "rgb24", "-f", "rawvideo", "-"])
        .output()
        .unwrap();
    assert!(reference.status.success());
    assert_eq!(reference.stdout.len(), first_frame.len());
    let error = reference
        .stdout
        .iter()
        .zip(&first_frame)
        .map(|(a, b)| f64::from(a.abs_diff(*b)))
        .sum::<f64>()
        / first_frame.len() as f64;
    assert!(
        error < 5.0,
        "restored video must agree with restored still within HEVC/chroma error, MAE={error}"
    );
}

#[cfg(feature = "underwater-ai")]
#[test]
fn ai_restoration_is_applied_to_selected_images_and_stitched_video() {
    restoration_exports_match_standalone_color_stage(ProcessingBackend::Cpu);
}

#[cfg(all(feature = "gpu", feature = "underwater-ai"))]
#[test]
fn gpu_video_applies_ai_restoration_to_selected_images_and_stitched_video() {
    if insta360_rs::gpu::available_adapters().is_empty() {
        assert!(
            std::env::var_os("INSTA360_RS_REQUIRE_GPU").is_none(),
            "required GPU adapter unavailable"
        );
        return;
    }
    restoration_exports_match_standalone_color_stage(ProcessingBackend::Gpu);
}

#[cfg(not(feature = "underwater-ai"))]
#[test]
fn unavailable_ai_fails_preflight_and_both_exports_before_creating_outputs() {
    let directory = tempfile::tempdir().unwrap();
    let inputs = fixture(
        directory.path(),
        "Insta360 ONE X2",
        41,
        3,
        Layout::Packed,
        6,
        "0",
        false,
    );
    let mut settings = config();
    settings.underwater_color.mode = insta360_rs::UnderwaterColorMode::Ai;
    let exporter = Exporter::new(inputs, settings).unwrap();
    assert!(exporter
        .preflight_video(&VideoExportOptions::default())
        .unwrap_err()
        .to_string()
        .contains("underwater-ai"));
    let image_dir = directory.path().join("ai-images");
    assert!(exporter
        .export_frames(
            &image_dir,
            FrameSelection::Indices(vec![0]),
            ImageExportOptions::default()
        )
        .wait()
        .is_err());
    assert!(!image_dir.exists());
    let video = directory.path().join("ai.mp4");
    assert!(exporter
        .export_video(&video, VideoExportOptions::default())
        .wait()
        .is_err());
    assert!(!video.exists());
}

#[cfg(feature = "gpu")]
#[test]
fn optional_gpu_timestamps_preserve_pixels_and_require_explicit_gpu() {
    use insta360_rs::media::RecordingFrameRenderer;
    let directory = tempfile::tempdir().unwrap();
    let inputs = fixture(
        directory.path(),
        "Insta360 X5",
        113,
        6,
        Layout::Tracks,
        3,
        "0.25",
        false,
    );
    let sequence = RecordingSequence::single(inputs).unwrap();
    let mut settings = config();
    assert!(
        RecordingFrameRenderer::new_with_gpu_timing(sequence.clone(), settings.clone()).is_err()
    );
    if insta360_rs::gpu::available_adapters().is_empty() {
        assert!(std::env::var_os("INSTA360_RS_REQUIRE_GPU").is_none());
        return;
    }
    settings.backend = ProcessingBackend::Gpu;
    let cancel = AtomicBool::new(false);
    let mut reader = PairedReader::open(&sequence, Duration::ZERO).unwrap();
    let pair = reader.next_pair(&cancel).unwrap().unwrap();
    let mut normal = RecordingFrameRenderer::new(sequence.clone(), settings.clone()).unwrap();
    let mut timed = RecordingFrameRenderer::new_with_gpu_timing(sequence, settings).unwrap();
    assert!(timed.gpu_timings().is_none());
    for width in [128, 256, 256] {
        let projection = EquirectangularProjection {
            width,
            height: width / 2,
        };
        let expected = normal.render(&pair, projection, &cancel).unwrap();
        assert!(normal.gpu_timings().is_none());
        let measured = timed.render(&pair, projection, &cancel).unwrap();
        assert_eq!(expected.frame, measured.frame);
        if let Some(times) = timed.gpu_timings() {
            assert!(times.radiometry_ms.unwrap() >= 0.);
            assert!(times.stitch_ms >= 0.);
            assert!(times.pack_ms.unwrap() >= 0.);
        }
    }
}

#[test]
fn reusable_exact_frame_rendering_matches_still_export_for_every_layout() {
    use insta360_rs::media::{inspect_frame_dimensions, RecordingFrameRenderer};
    use insta360_rs::SeamBlend;
    let cancel = AtomicBool::new(false);
    for layout in [Layout::Tracks, Layout::Legacy, Layout::Packed] {
        let directory = tempfile::tempdir().unwrap();
        let inputs = fixture(
            directory.path(),
            "Insta360 X5",
            113,
            6,
            layout,
            3,
            "0.25",
            false,
        );
        let sequence = RecordingSequence::single(inputs.clone()).unwrap();
        let dimensions = inspect_frame_dimensions(&sequence).unwrap();
        assert_eq!((dimensions[0].width, dimensions[0].height), (64, 64));
        let settings = config();
        let projection = settings.projection.unwrap();
        let info = RecordingFrameRenderer::preflight(&sequence, &settings, None, &cancel).unwrap();
        assert_eq!(info[0].projection, projection);
        let mut renderer = RecordingFrameRenderer::new(sequence.clone(), settings.clone()).unwrap();
        assert_eq!(renderer.prepare_all(None, &cancel).unwrap(), info);
        let mut reader = PairedReader::open(&sequence, Duration::ZERO).unwrap();
        let pair = reader.next_pair(&cancel).unwrap().unwrap();
        let identity = pair.identity();
        let originals = [pair.a.data(0).to_vec(), pair.b.data(0).to_vec()];
        let output = renderer.render(&pair, projection, &cancel).unwrap();
        assert_eq!(output.info, info[0]);
        assert_eq!(output.backend.selected, insta360_rs::EffectiveBackend::Cpu);
        assert_eq!(pair.identity(), identity);
        assert_eq!(pair.a.data(0), originals[0]);
        assert_eq!(pair.b.data(0), originals[1]);
        let export = |settings, name: &str| {
            let exported = Exporter::new(inputs.clone(), settings)
                .unwrap()
                .export_frames(
                    directory.path().join(name),
                    FrameSelection::Indices(vec![0]),
                    ImageExportOptions::default(),
                )
                .wait()
                .unwrap();
            image::open(&exported.outputs[0])
                .unwrap()
                .to_rgb8()
                .into_raw()
        };
        assert_eq!(output.frame.as_rgb8(), export(settings.clone(), "still"));
        assert!(matches!(
            renderer.render(&pair, projection, &AtomicBool::new(true)),
            Err(insta360_rs::Error::Cancelled)
        ));
        assert_eq!(
            renderer
                .render(&pair, projection, &cancel)
                .unwrap()
                .frame
                .as_rgb8(),
            output.frame.as_rgb8()
        );
        // The fixture has a red and a blue eye. Verify the explicit blend
        // reaches both the preview and export paths on this same source pair.
        let single = StitchConfig {
            seam_blend: SeamBlend::SingleBand,
            ..settings
        };
        let preview = RecordingFrameRenderer::new(sequence, single.clone())
            .unwrap()
            .render(&pair, projection, &cancel)
            .unwrap();
        assert_ne!(
            preview.frame, output.frame,
            "{layout:?} ignored single-band blending"
        );
        assert_eq!(preview.frame.as_rgb8(), export(single, "single"));
    }
}

fn texture_limit_recording(directory: &Path) -> InputSet {
    let source = directory.join("wide.insv");
    // A wide, short MJPEG lens exceeds the GPU texture limit with little memory.
    #[cfg(feature = "gpu")]
    let width = wgpu::Limits::default().max_texture_dimension_2d + 2;
    #[cfg(not(feature = "gpu"))]
    let width = 64;
    run(Command::new("ffmpeg")
        .args(["-v", "error", "-f", "lavfi", "-i"])
        .arg(format!("color=red:s={width}x64:r=2"))
        .args(["-f", "lavfi", "-i"])
        .arg(format!("color=blue:s={width}x64:r=2"))
        .args([
            "-map", "0:v", "-map", "1:v", "-t", "1", "-c:v", "mjpeg", "-f", "mp4",
        ])
        .arg(&source));
    OpenOptions::new()
        .append(true)
        .open(&source)
        .unwrap()
        .write_all(&trailer("Insta360 X5", 113, 6, Layout::Tracks))
        .unwrap();
    InputSet::discover(source).unwrap()
}

#[test]
fn native_texture_limits_recover_on_cpu_for_auto_renders_and_exports() {
    use insta360_rs::media::RecordingFrameRenderer;
    use insta360_rs::{EffectiveBackend, Error, GpuFailureCode};

    let directory = tempfile::tempdir().unwrap();
    let inputs = texture_limit_recording(directory.path());
    let sequence = RecordingSequence::single(inputs.clone()).unwrap();
    let cancel = AtomicBool::new(false);
    let mut reader = PairedReader::open(&sequence, Duration::ZERO).unwrap();
    let pair = reader.next_pair(&cancel).unwrap().unwrap();
    let projection = config().projection.unwrap();
    let settings = |backend| StitchConfig {
        backend,
        seam_blend: insta360_rs::SeamBlend::SingleBand,
        ..config()
    };
    let explicit = RecordingFrameRenderer::new(sequence.clone(), settings(ProcessingBackend::Gpu))
        .and_then(|mut renderer| renderer.render(&pair, projection, &cancel));
    let Err(Error::GpuUnavailable(failure)) = explicit else {
        panic!("the explicit GPU request must report its actual limit");
    };
    #[cfg(feature = "gpu")]
    if !insta360_rs::gpu::available_adapters().is_empty() {
        assert_eq!(failure.code, GpuFailureCode::UnsupportedLimits, "{failure}");
    } else {
        assert_eq!(failure.code, GpuFailureCode::NoCompatibleAdapter);
    }
    #[cfg(not(feature = "gpu"))]
    assert_eq!(failure.code, GpuFailureCode::NotCompiled);

    let mut cpu =
        RecordingFrameRenderer::new(sequence.clone(), settings(ProcessingBackend::Cpu)).unwrap();
    let reference = cpu.render(&pair, projection, &cancel).unwrap();
    assert!(reference.backend.fallback.is_none());
    // This pair distinguishes an explicit blend from its automatic two-band
    // default. Falling back must keep the requested pixels on the CPU.
    let automatic_blend = RecordingFrameRenderer::new(sequence.clone(), config())
        .unwrap()
        .render(&pair, projection, &cancel)
        .unwrap();
    assert_ne!(reference.frame, automatic_blend.frame);
    assert!(reference
        .frame
        .as_rgb8()
        .as_chunks::<3>()
        .0
        .iter()
        .any(|p| p[0] > 200 && p[2] < 40));
    assert!(reference
        .frame
        .as_rgb8()
        .as_chunks::<3>()
        .0
        .iter()
        .any(|p| p[2] > 200 && p[0] < 40));

    let auto = settings(ProcessingBackend::Auto);
    let mut renderer = RecordingFrameRenderer::new(sequence, auto.clone()).unwrap();
    assert!(matches!(
        renderer.render(&pair, projection, &AtomicBool::new(true)),
        Err(Error::Cancelled)
    ));
    assert!(matches!(
        renderer.render(
            &pair,
            EquirectangularProjection {
                width: 3,
                height: 2
            },
            &cancel
        ),
        Err(Error::InvalidMedia(_))
    ));
    let actual = renderer.render(&pair, projection, &cancel).unwrap();
    assert_eq!(actual.backend.requested, ProcessingBackend::Auto);
    assert_eq!(actual.backend.selected, EffectiveBackend::Cpu);
    assert_eq!(actual.backend.fallback.as_ref().unwrap().code, failure.code);
    assert_eq!(actual.frame.as_rgb8(), reference.frame.as_rgb8());

    let exporter = Exporter::new(inputs.clone(), auto).unwrap();
    let invalid_dir = directory.path().join("invalid");
    let invalid = exporter.export_frames(
        &invalid_dir,
        FrameSelection::Indices(vec![]),
        ImageExportOptions::default(),
    );
    while let Some(event) = invalid.recv_event_timeout(Duration::from_secs(30)) {
        use insta360_rs::media::ExportEvent;
        assert!(!matches!(
            event,
            ExportEvent::Warning(_) | ExportEvent::BackendSelected(_)
        ));
    }
    assert!(matches!(invalid.wait(), Err(Error::InvalidMedia(_))));
    assert!(!invalid_dir.exists());

    let stills = exporter
        .export_frames(
            directory.path().join("frames"),
            FrameSelection::Indices(vec![0, 1]),
            ImageExportOptions::default(),
        )
        .wait()
        .unwrap();
    assert_eq!(stills.backend, actual.backend);
    assert_eq!(stills.frames_written, 2);
    for path in &stills.outputs {
        assert_eq!(
            image::open(path).unwrap().to_rgb8().as_raw(),
            reference.frame.as_rgb8()
        );
    }

    let video = directory.path().join("auto.mp4");
    let movie = exporter
        .export_video(
            &video,
            VideoExportOptions {
                acceleration: MediaAcceleration::Software,
                audio: AudioPolicy::Drop,
                ..Default::default()
            },
        )
        .wait()
        .unwrap();
    assert_eq!(movie.backend, actual.backend);
    assert_eq!(movie.frames_written, 2);
    let reader = ffmpeg_next::format::input(&video).unwrap();
    let video_track = reader
        .streams()
        .best(ffmpeg_next::media::Type::Video)
        .unwrap();
    assert_eq!(video_track.frames(), 2);
    assert_eq!(video_track.parameters().id(), ffmpeg_next::codec::Id::HEVC);

    let explicit_output = directory.path().join("strict");
    let rejected = Exporter::new(inputs, settings(ProcessingBackend::Gpu))
        .unwrap()
        .export_frames(
            &explicit_output,
            FrameSelection::Indices(vec![0, 1]),
            ImageExportOptions::default(),
        )
        .wait();
    assert!(
        matches!(rejected, Err(Error::GpuUnavailable(ref reason)) if reason.code == failure.code)
    );
    assert!(!explicit_output.exists() || explicit_output.read_dir().unwrap().next().is_none());
}

#[test]
fn cancelling_the_automatic_cpu_restart_rolls_back_its_outputs() {
    use insta360_rs::media::ExportEvent;
    let directory = tempfile::tempdir().unwrap();
    let inputs = texture_limit_recording(directory.path());
    let config = StitchConfig {
        backend: ProcessingBackend::Auto,
        ..config()
    };
    let exporter = Exporter::new(inputs, config).unwrap();
    let target = directory.path().join("cancelled");
    let job = exporter.export_frames(
        &target,
        FrameSelection::Timestamps((0..10_000).map(Duration::from_micros).collect()),
        ImageExportOptions::default(),
    );
    loop {
        let event = job
            .recv_event_timeout(Duration::from_secs(30))
            .expect("waiting for the actual CPU restart");
        if let ExportEvent::BackendSelected(report) = event {
            if report.fallback.is_some() {
                assert_eq!(report.selected, insta360_rs::EffectiveBackend::Cpu);
                job.cancel();
                break;
            }
        }
    }
    assert!(matches!(job.wait(), Err(insta360_rs::Error::Cancelled)));
    assert!(!target.exists() || target.read_dir().unwrap().next().is_none());
}

#[test]
fn instance_preflight_retains_preparation_and_recovers_after_failed_rechecks() {
    use insta360_rs::media::RecordingFrameRenderer;
    let directory = tempfile::tempdir().unwrap();
    let inputs = fixture(
        directory.path(),
        "Insta360 X5",
        113,
        6,
        Layout::Tracks,
        2,
        "0",
        false,
    );
    let path = inputs.paths()[0].clone();
    let sequence = RecordingSequence::single(inputs).unwrap();
    let cancel = AtomicBool::new(false);
    let pair = PairedReader::open(&sequence, Duration::ZERO)
        .unwrap()
        .next_pair(&cancel)
        .unwrap()
        .unwrap();
    let mut settings = config();
    settings.projection = None;
    #[cfg(feature = "underwater-ai")]
    {
        settings.underwater_color.mode = insta360_rs::UnderwaterColorMode::Ai;
    }
    let mut renderer = RecordingFrameRenderer::new(sequence, settings).unwrap();
    let reports = renderer.prepare_all(None, &cancel).unwrap();
    let projection = EquirectangularProjection {
        width: 128,
        height: 64,
    };
    assert_eq!(reports[0].projection, projection, "native lens default");
    let expected = renderer.render_strict(&pair, projection, &cancel).unwrap();
    assert!(matches!(
        renderer.prepare_all(None, &AtomicBool::new(true)),
        Err(insta360_rs::Error::Cancelled)
    ));
    assert!(renderer
        .prepare_all(
            Some(EquirectangularProjection {
                width: 127,
                height: 64,
            }),
            &cancel,
        )
        .is_err());
    // A metadata reload would now fail. Rendering the retained exact pair must
    // still work, and even a failed decoder recheck must leave preparation usable.
    let moved = directory.path().join("temporarily-moved.insv");
    std::fs::rename(&path, &moved).unwrap();
    assert!(renderer.prepare_all(None, &cancel).is_err());
    let reused = renderer.render_strict(&pair, projection, &cancel).unwrap();
    assert_eq!(reused.frame.as_rgb8(), expected.frame.as_rgb8());
    assert_eq!(reused.info, reports[0]);
    std::fs::rename(moved, path).unwrap();
    let override_projection = EquirectangularProjection {
        width: 256,
        height: 128,
    };
    assert_eq!(
        renderer
            .prepare_all(Some(override_projection), &cancel)
            .unwrap()[0]
            .projection,
        override_projection
    );
    assert_eq!(renderer.prepare_all(None, &cancel).unwrap(), reports);
    assert_eq!(
        renderer
            .render_strict(&pair, projection, &cancel)
            .unwrap()
            .frame
            .as_rgb8(),
        expected.frame.as_rgb8()
    );
}

#[test]
fn native_color_needs_no_calibration_and_applies_ilog_before_independent_restoration() {
    use insta360_rs::media::NativeColorProcessor;
    use insta360_rs::{ColorConversion, UnderwaterColorMode, UnderwaterColorOptions};
    for (name, lens_id, lut_id) in [
        ("Insta360 X5", 113, "studio-i-log-x5-rec709"),
        ("Insta360 X6", 193, "studio-i-log-x6-rec709"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let inputs = fixture(
            directory.path(),
            name,
            lens_id,
            6,
            Layout::Tracks,
            3,
            "0.25",
            false,
        );
        let mut sequence = RecordingSequence::single(inputs).unwrap();
        sequence.chapters[0].inspection.metadata.offsets.clear();
        sequence.chapters[0].inspection.metadata.recorded_color_mode =
            Some(insta360_rs::container::RecordedColorMode::ILog);
        let cancel = AtomicBool::new(false);
        let mut reader = PairedReader::open(&sequence, Duration::ZERO).unwrap();
        let pair = reader.next_pair(&cancel).unwrap().unwrap();
        let mut original = NativeColorProcessor::new(
            sequence.clone(),
            ColorConversion::Preserve,
            UnderwaterColorOptions::default(),
        )
        .unwrap();
        assert!(!original.requires_processing(0).unwrap());
        let original = original.process(&pair, None, &cancel).unwrap();
        let lut = insta360_rs::color::CubeLut::load_bundled(lut_id).unwrap();
        for mode in [
            UnderwaterColorMode::Off,
            #[cfg(feature = "underwater-ai")]
            UnderwaterColorMode::Ai,
        ] {
            let options = UnderwaterColorOptions {
                mode,
                ..UnderwaterColorOptions::default()
            };
            let mut processor =
                NativeColorProcessor::new(sequence.clone(), ColorConversion::Auto, options)
                    .unwrap();
            assert!(
                processor.requires_processing(0).unwrap(),
                "Auto resolves I-Log even when restoration is Off"
            );
            assert_eq!(
                processor.preflight(Some(128), &cancel).unwrap()[0].width,
                64,
                "native processing does not upscale"
            );
            let actual = processor.process(&pair, None, &cancel).unwrap();
            let repeated = processor.process(&pair, None, &cancel).unwrap();
            let mut reference = insta360_rs::underwater::UnderwaterColorSession::prepare(
                options,
                64,
                64,
                12,
                1,
                &insta360_rs::assets::BundledAssetProvider,
            )
            .unwrap();
            for index in 0..2 {
                let mut expected = original[index].as_rgb8().to_vec();
                lut.apply_rgb8(&mut expected).unwrap();
                reference.reset();
                reference
                    .process_rgb8(&mut expected, pair.timestamp_micros as f64 / 1_000_000.0)
                    .unwrap();
                assert_eq!(actual[index].as_rgb8(), expected);
                assert_eq!(actual[index].as_rgb8(), repeated[index].as_rgb8());
            }
            assert!(matches!(
                processor.process(&pair, None, &AtomicBool::new(true)),
                Err(insta360_rs::Error::Cancelled)
            ));
            let scaled = processor.process(&pair, Some(32), &cancel).unwrap();
            assert_eq!((scaled[0].width(), scaled[0].height()), (32, 32));
        }
    }
}

#[test]
fn frame_preflight_checks_dimensions_color_resources_and_exact_pair_contract() {
    use insta360_rs::media::RecordingFrameRenderer;
    let directory = tempfile::tempdir().unwrap();
    let inputs = fixture(
        directory.path(),
        "Insta360 X5",
        113,
        6,
        Layout::Tracks,
        2,
        "0",
        false,
    );
    let sequence = RecordingSequence::single(inputs).unwrap();
    let settings = StitchConfig {
        #[cfg(feature = "underwater-ai")]
        underwater_color: insta360_rs::UnderwaterColorOptions {
            mode: insta360_rs::UnderwaterColorMode::Ai,
            ..Default::default()
        },
        ..config()
    };
    let cancel = AtomicBool::new(false);
    for projection in [
        EquirectangularProjection {
            width: 63,
            height: 32,
        },
        #[cfg(feature = "underwater-ai")]
        EquirectangularProjection {
            width: 16384,
            height: 8192,
        },
    ] {
        assert!(
            RecordingFrameRenderer::preflight(&sequence, &settings, Some(projection), &cancel)
                .is_err()
        );
    }
    let projection = settings.projection.unwrap();
    let mut renderer = RecordingFrameRenderer::new(sequence.clone(), settings).unwrap();
    let mut pair = PairedReader::open(&sequence, Duration::ZERO)
        .unwrap()
        .next_pair(&cancel)
        .unwrap()
        .unwrap();
    pair.b_pts += 1;
    assert!(renderer.render(&pair, projection, &cancel).is_err());
    pair.b_pts -= 1;
    assert!(renderer.render(&pair, projection, &cancel).is_ok());
    pair.a.set_pts(Some(pair.a_pts + 1));
    assert!(renderer.render(&pair, projection, &cancel).is_err());
    pair.a.set_pts(Some(pair.a_pts));
    let timestamp = pair.timestamp_micros;
    pair.timestamp_micros = 10_000_000;
    assert!(renderer.render(&pair, projection, &cancel).is_err());
    pair.timestamp_micros = timestamp;
    assert!(renderer.render(&pair, projection, &cancel).is_ok());
    pair.chapter_index = 2;
    assert!(renderer.render(&pair, projection, &cancel).is_err());
}

#[cfg(feature = "underwater-ai")]
#[test]
fn continuous_renderers_retain_independent_color_history_and_reset_for_stills() {
    use insta360_rs::media::{NativeColorProcessor, RecordingFrameRenderer};
    use insta360_rs::underwater::UnderwaterColorSession;
    use insta360_rs::{ColorConversion, UnderwaterColorMode, UnderwaterColorOptions};
    let directory = tempfile::tempdir().unwrap();
    let sequence = RecordingSequence::single(fixture(
        directory.path(),
        "Insta360 X5",
        113,
        6,
        Layout::Tracks,
        3,
        "0.25",
        false,
    ))
    .unwrap();
    let options = UnderwaterColorOptions {
        mode: UnderwaterColorMode::Ai,
        ..Default::default()
    };
    let cancel = AtomicBool::new(false);
    let mut reader = PairedReader::open(&sequence, Duration::ZERO).unwrap();
    let mut original = NativeColorProcessor::new(
        sequence.clone(),
        ColorConversion::Preserve,
        UnderwaterColorOptions::default(),
    )
    .unwrap();
    let mut native =
        NativeColorProcessor::new(sequence.clone(), ColorConversion::Preserve, options).unwrap();
    let mut native_reference: [_; 2] = std::array::from_fn(|_| {
        UnderwaterColorSession::prepare(
            options,
            64,
            64,
            12,
            1,
            &insta360_rs::assets::BundledAssetProvider,
        )
        .unwrap()
    });
    let mut panorama_reference = UnderwaterColorSession::prepare(
        options,
        128,
        64,
        12,
        1,
        &insta360_rs::assets::BundledAssetProvider,
    )
    .unwrap();
    let projection = EquirectangularProjection {
        width: 128,
        height: 64,
    };
    let base_config = StitchConfig {
        color_conversion: ColorConversion::Preserve,
        ..config()
    };
    let mut panorama_original =
        RecordingFrameRenderer::new(sequence.clone(), base_config.clone()).unwrap();
    let mut panorama = RecordingFrameRenderer::new(
        sequence.clone(),
        StitchConfig {
            underwater_color: options,
            ..base_config
        },
    )
    .unwrap();
    let mut last = None;
    let mut last_native = None;
    for (a_luma, b_luma) in [(60, 150), (130, 35), (100, 80)] {
        let mut pair = reader.next_pair(&cancel).unwrap().unwrap();
        // Independent changing gray lenses exercise temporal history without
        // degenerate channel means from the encoded fixture's saturated colors.
        for (frame, luma) in [(&mut pair.a, a_luma), (&mut pair.b, b_luma)] {
            frame.data_mut(0).fill(luma);
            frame.data_mut(1).fill(128);
            frame.data_mut(2).fill(128);
        }
        let raw = original.process(&pair, None, &cancel).unwrap();
        let rendered = native.process_continuous(&pair, None, &cancel).unwrap();
        let pts = pair.timestamp_micros as f64 / 1_000_000.0;
        for index in 0..2 {
            let mut expected = raw[index].as_rgb8().to_vec();
            native_reference[index]
                .process_rgb8_continuous(&mut expected, pts)
                .unwrap();
            assert_eq!(
                rendered[index].as_rgb8(),
                expected,
                "each lens owns its temporal history"
            );
        }
        let mut expected = panorama_original
            .render(&pair, projection, &cancel)
            .unwrap()
            .frame
            .into_rgb8();
        panorama_reference
            .process_rgb8_continuous(&mut expected, pts)
            .unwrap();
        assert_eq!(
            panorama
                .render_continuous(&pair, projection, &cancel)
                .unwrap()
                .frame
                .as_rgb8(),
            expected
        );
        last_native = Some(rendered);
        last = Some(pair);
    }
    let pair = last.unwrap();
    let mut independent_still =
        NativeColorProcessor::new(sequence, ColorConversion::Preserve, options).unwrap();
    let expected = independent_still.process(&pair, None, &cancel).unwrap();
    assert_ne!(
        last_native.unwrap()[0].as_rgb8(),
        expected[0].as_rgb8(),
        "continuous history must survive successive source frames"
    );
    let repeated = native.process_continuous(&pair, None, &cancel).unwrap();
    assert_eq!(
        repeated[0].as_rgb8(),
        expected[0].as_rgb8(),
        "non-increasing PTS resets preview history"
    );
    native.reset_continuous();
    let reset = native.process_continuous(&pair, None, &cancel).unwrap();
    assert_eq!(reset[1].as_rgb8(), expected[1].as_rgb8());
    let still = panorama.render(&pair, projection, &cancel).unwrap();
    panorama.reset_continuous();
    assert_eq!(
        panorama
            .render_continuous(&pair, projection, &cancel)
            .unwrap()
            .frame
            .as_rgb8(),
        still.frame.as_rgb8()
    );
}

#[cfg(feature = "underwater-ai")]
#[test]
fn failed_second_lens_resets_both_continuous_color_histories() {
    use insta360_rs::media::NativeColorProcessor;
    use insta360_rs::{ColorConversion, UnderwaterColorMode, UnderwaterColorOptions};

    let directory = tempfile::tempdir().unwrap();
    let sequence = RecordingSequence::single(fixture(
        directory.path(),
        "Insta360 X5",
        113,
        6,
        Layout::Tracks,
        4,
        "0.25",
        false,
    ))
    .unwrap();
    let options = UnderwaterColorOptions {
        mode: UnderwaterColorMode::Ai,
        ..Default::default()
    };
    let processor =
        || NativeColorProcessor::new(sequence.clone(), ColorConversion::Preserve, options).unwrap();
    let mut actual = processor();
    let mut uninterrupted = processor();
    let cancel = AtomicBool::new(false);
    let mut reader = PairedReader::open(&sequence, Duration::ZERO).unwrap();
    let mut pairs = Vec::new();
    for (a_luma, b_luma) in [(60, 150), (130, 35), (70, 180), (100, 80)] {
        let mut pair = reader.next_pair(&cancel).unwrap().unwrap();
        for (frame, luma) in [(&mut pair.a, a_luma), (&mut pair.b, b_luma)] {
            frame.data_mut(0).fill(luma);
            frame.data_mut(1).fill(128);
            frame.data_mut(2).fill(128);
        }
        pairs.push(pair);
    }
    for pair in &pairs[..2] {
        actual.process_continuous(pair, None, &cancel).unwrap();
        uninterrupted
            .process_continuous(pair, None, &cancel)
            .unwrap();
    }

    let failed = &mut pairs[2];
    failed.b.set_color_transfer_characteristic(
        ffmpeg_next::util::color::TransferCharacteristic::SMPTE2084,
    );
    // The altered transfer marker does not invalidate the exact pair contract.
    // With restoration enabled, lens A is processed before lens B's HDR check.
    NativeColorProcessor::new(
        sequence.clone(),
        ColorConversion::Preserve,
        UnderwaterColorOptions::default(),
    )
    .unwrap()
    .process(failed, None, &cancel)
    .unwrap();
    let failure = actual
        .process_continuous(failed, None, &cancel)
        .unwrap_err();
    assert!(
        matches!(failure, insta360_rs::Error::MissingCapability(ref reason) if reason.contains("HDR tone mapper")),
        "expected the second lens's transfer rejection: {failure}"
    );

    let next = &pairs[3];
    let expected = processor().process_continuous(next, None, &cancel).unwrap();
    let old_history = uninterrupted
        .process_continuous(next, None, &cancel)
        .unwrap();
    let recovered = actual.process_continuous(next, None, &cancel).unwrap();
    for index in 0..2 {
        assert_ne!(
            old_history[index].as_rgb8(),
            expected[index].as_rgb8(),
            "fixture must expose retained lens {index} history"
        );
        assert_eq!(
            recovered[index].as_rgb8(),
            expected[index].as_rgb8(),
            "a failed pair must reset lens {index}, including the already processed first lens"
        );
    }
}

#[test]
fn retained_seam_geometry_rejects_reinspection_of_a_replaced_file() {
    use insta360_rs::media::RecordingFrameRenderer;
    let directory = tempfile::tempdir().unwrap();
    let inputs = fixture(
        directory.path(),
        "Insta360 X5",
        113,
        6,
        Layout::Tracks,
        2,
        "0",
        false,
    );
    let cancel = AtomicBool::new(false);
    let settings = StitchConfig {
        seam_mode: insta360_rs::SeamMode::Dynamic,
        ..config()
    };
    let projection = EquirectangularProjection {
        width: 64,
        height: 32,
    };
    let open = || {
        let sequence = RecordingSequence::single(inputs.clone()).unwrap();
        let mut reader = PairedReader::open(&sequence, Duration::ZERO).unwrap();
        let pair = reader.next_pair(&cancel).unwrap().unwrap();
        (
            RecordingFrameRenderer::new(sequence, settings.clone()).unwrap(),
            pair,
        )
    };
    let (mut preview, pair) = open();
    let plan = preview
        .render(&pair, projection, &cancel)
        .unwrap()
        .stitch_plan
        .unwrap();
    let (mut same, first) = open();
    same.render_with_stitch_plan(&first, projection, Arc::clone(&plan), &cancel)
        .unwrap();

    let path = &inputs.paths()[0];
    let saved = path.with_extension("saved");
    fs::rename(path, &saved).unwrap();
    fs::copy(saved, path).unwrap();
    let (mut replacement, first) = open();
    assert_eq!(pair.identity(), first.identity());
    assert!(matches!(
        replacement.render_with_stitch_plan(&first, projection, plan, &cancel),
        Err(insta360_rs::Error::InvalidMedia(_))
    ));
}

#[cfg(feature = "ai-stitching")]
#[test]
fn ai_stitching_renders_earlier_and_unregistered_panoramic_cameras() {
    use insta360_rs::media::RecordingFrameRenderer;
    use insta360_rs::SeamMode;
    let cancel = AtomicBool::new(false);
    for (name, lens, version) in [("Insta360 ONE X2", 41, 3), ("Future Panorama", 113, 6)] {
        let directory = tempfile::tempdir().unwrap();
        let inputs = fixture(
            directory.path(),
            name,
            lens,
            version,
            Layout::Tracks,
            2,
            "0",
            false,
        );
        let sequence = RecordingSequence::single(inputs).unwrap();
        let mut reader = PairedReader::open(&sequence, Duration::ZERO).unwrap();
        let first = reader.next_pair(&cancel).unwrap().unwrap();
        let mut settings = config();
        settings.seam_mode = SeamMode::Ai;
        let mut renderer = RecordingFrameRenderer::new(sequence, settings).unwrap();
        let size = EquirectangularProjection {
            width: 64,
            height: 32,
        };
        let still = renderer.render(&first, size, &cancel).unwrap();
        assert_eq!(still.stitch_plan.unwrap().mode(), SeamMode::Ai, "{name}");
    }
}

#[test]
fn retained_seam_geometry_is_exact_pair_bound_and_survives_save_resize() {
    use insta360_rs::media::RecordingFrameRenderer;
    use insta360_rs::{SeamBlend, SeamMode};
    let directory = tempfile::tempdir().unwrap();
    let inputs = fixture(
        directory.path(),
        "Insta360 X5",
        113,
        6,
        Layout::Tracks,
        2,
        "0",
        false,
    );
    let sequence = RecordingSequence::single(inputs).unwrap();
    let cancel = AtomicBool::new(false);
    let mut reader = PairedReader::open(&sequence, Duration::ZERO).unwrap();
    let first = reader.next_pair(&cancel).unwrap().unwrap();
    let second = reader.next_pair(&cancel).unwrap().unwrap();
    for seam_mode in [SeamMode::Dynamic, SeamMode::OpticalFlow, SeamMode::Ai]
        .into_iter()
        .filter(|mode| mode.unavailable_reason().is_none())
    {
        let mut settings = config();
        settings.seam_mode = seam_mode;
        let preview_size = EquirectangularProjection {
            width: 64,
            height: 32,
        };
        let save_size = EquirectangularProjection {
            width: 128,
            height: 64,
        };
        let mut renderer = RecordingFrameRenderer::new(sequence.clone(), settings.clone()).unwrap();
        let still = renderer.render(&first, preview_size, &cancel).unwrap();
        let preview = renderer
            .render_continuous(&first, preview_size, &cancel)
            .unwrap();
        assert_eq!(
            preview.frame, still.frame,
            "preview scheduling changed {seam_mode:?} pixels"
        );
        let restored_still = renderer.render(&first, preview_size, &cancel).unwrap();
        assert_eq!(
            restored_still.frame, still.frame,
            "returning to still scheduling changed pixels"
        );
        let plan = preview.stitch_plan.unwrap();
        assert_eq!(plan.mode(), seam_mode);

        // Save changes output size and may select a different backend; the source
        // pair's prepared geometry is retained, rather than being estimated again.
        settings.projection = Some(save_size);
        let mut save = RecordingFrameRenderer::new(sequence.clone(), settings.clone()).unwrap();
        let saved = save
            .render_with_stitch_plan(&first, save_size, Arc::clone(&plan), &cancel)
            .unwrap();
        assert!(Arc::ptr_eq(saved.stitch_plan.as_ref().unwrap(), &plan));
        let independently_prepared = save.render(&first, save_size, &cancel).unwrap();
        assert_eq!(saved.frame, independently_prepared.frame);

        assert!(matches!(
            save.render_with_stitch_plan(&second, save_size, Arc::clone(&plan), &cancel),
            Err(insta360_rs::Error::InvalidMedia(_))
        ));
        assert!(matches!(
            save.render_with_stitch_plan(
                &first,
                save_size,
                Arc::clone(&plan),
                &AtomicBool::new(true)
            ),
            Err(insta360_rs::Error::Cancelled)
        ));
        let next = save.render(&second, save_size, &cancel).unwrap();
        assert!(
            !Arc::ptr_eq(next.stitch_plan.as_ref().unwrap(), &plan),
            "cancelled retained render must not leak its plan to the next pair"
        );

        // A retained preview also identifies the requested rendering recipe.
        // Even an explicit choice equivalent to Auto for these optics is a change.
        let mut changed = settings.clone();
        changed.seam_blend = SeamBlend::TwoBand;
        let mut changed = RecordingFrameRenderer::new(sequence.clone(), changed).unwrap();
        assert!(matches!(
            changed.render_with_stitch_plan(&first, save_size, Arc::clone(&plan), &cancel),
            Err(insta360_rs::Error::InvalidMedia(_))
        ));

        settings.seam_mode = SeamMode::Fixed;
        let mut fixed = RecordingFrameRenderer::new(sequence.clone(), settings).unwrap();
        assert!(matches!(
            fixed.render_with_stitch_plan(&first, save_size, plan, &cancel),
            Err(insta360_rs::Error::InvalidMedia(_))
        ));
        assert!(fixed
            .render(&first, save_size, &cancel)
            .unwrap()
            .stitch_plan
            .is_none());
    }
}

#[cfg(not(feature = "ai-stitching"))]
#[test]
fn disabled_ai_stitching_fails_renderer_before_source_or_backend_preparation() {
    use insta360_rs::media::RecordingFrameRenderer;
    use insta360_rs::{Error, SeamMode};

    // Dimension inspection would reject this sequence. Missing AI support must
    // win before that inspection or any backend/model resources are prepared.
    let sequence = RecordingSequence {
        chapters: Vec::new(),
        duration: Duration::ZERO,
        complete: true,
        warnings: Vec::new(),
    };
    for backend in [
        ProcessingBackend::Auto,
        ProcessingBackend::Cpu,
        ProcessingBackend::Gpu,
    ] {
        let settings = StitchConfig {
            seam_mode: SeamMode::Ai,
            backend,
            ..config()
        };
        assert!(matches!(
            RecordingFrameRenderer::new(sequence.clone(), settings.clone()),
            Err(Error::MissingCapability(reason)) if reason.contains("ai-stitching")
        ));
        assert!(matches!(
            RecordingFrameRenderer::preflight(&sequence, &settings, None, &AtomicBool::new(false)),
            Err(Error::MissingCapability(reason)) if reason.contains("ai-stitching")
        ));
    }
    assert!(matches!(
        RecordingFrameRenderer::new(sequence, config()),
        Err(Error::InvalidMedia(reason)) if reason == "recording sequence is empty"
    ));
}

#[cfg(not(feature = "ai-stitching"))]
#[test]
fn disabled_ai_stitching_fails_video_preflight_before_creating_outputs() {
    let directory = tempfile::tempdir().unwrap();
    let inputs = fixture(
        directory.path(),
        "Insta360 X5",
        113,
        6,
        Layout::Tracks,
        2,
        "0",
        false,
    );
    let mut settings = config();
    settings.seam_mode = insta360_rs::SeamMode::Ai;
    let exporter = Exporter::new(inputs, settings).unwrap();
    assert!(matches!(
        exporter.preflight_video(&VideoExportOptions::default()),
        Err(insta360_rs::Error::MissingCapability(_))
    ));
    let output = directory.path().join("unavailable.mp4");
    assert!(matches!(
        exporter
            .export_video(&output, VideoExportOptions::default())
            .wait(),
        Err(insta360_rs::Error::MissingCapability(_))
    ));
    assert!(!output.exists());
}

#[test]
fn preview_selection_preserves_track_legacy_and_packed_layout_identity() {
    use insta360_rs::paired::PreviewSelection;
    for layout in [Layout::Tracks, Layout::Legacy, Layout::Packed] {
        let directory = tempfile::tempdir().unwrap();
        let inputs = fixture(
            directory.path(),
            "Insta360 ONE X2",
            41,
            3,
            layout,
            12,
            "0.25",
            false,
        );
        let sequence = RecordingSequence::single(inputs).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut serial = PairedReader::open(&sequence, Duration::ZERO).unwrap();
        let mut expected = Vec::new();
        while let Some(pair) = serial.next_pair(&cancel).unwrap() {
            expected.push(pair.identity());
        }
        let mut reader =
            PairedPreviewReader::new(&sequence, PreviewAcceleration::Software).unwrap();
        for (advance, threshold, index) in [(3, None, 2), (2, Some(600), 8), (100, Some(5000), 11)]
        {
            reader.prefetch_next(cancel.clone()).unwrap();
            let pair = reader
                .next_selected_pair(
                    PreviewSelection {
                        advance: std::num::NonZeroU32::new(advance).unwrap(),
                        not_before: threshold.map(Duration::from_millis),
                    },
                    cancel.clone(),
                )
                .unwrap()
                .unwrap();
            assert_eq!(
                pair.identity(),
                expected[index],
                "{layout:?} source index {index}"
            );
            assert_lens_colors(&pair);
        }
        assert!(reader.next_pair(cancel.clone()).unwrap().is_none());
        assert_eq!(reader.decode_stats().validated_pairs, 12);
        assert_eq!(reader.decode_stats().materialized_pairs, 3);
        assert_eq!(reader.decode_stats().hardware_transfer_attempts, 0);
        assert_eq!(
            reader
                .seek_pair(Duration::ZERO, cancel)
                .unwrap()
                .unwrap()
                .identity(),
            expected[0]
        );
    }
}

#[test]
fn incompatible_high_depth_chroma_falls_back_before_render_and_strict_leaves_no_file() {
    use insta360_rs::media::inspect_video_bit_depth_with_cancel;
    use insta360_rs::VideoBitDepth;
    let dir = tempfile::tempdir().unwrap();
    let source = fixture(
        dir.path(),
        "Insta360 ONE X2",
        41,
        3,
        Layout::Packed,
        6,
        "0",
        false,
    );
    for (pixel, chroma) in [("yuv420p10le", 2), ("yuv422p10le", 0)] {
        let input = high_depth_with_layout(dir.path(), &source.paths()[0], "bt709", pixel, chroma);
        let sequence = RecordingSequence::single(input.clone()).unwrap();
        let cancelled = AtomicBool::new(true);
        assert!(matches!(
            inspect_video_bit_depth_with_cancel(
                &sequence,
                &config(),
                VideoBitDepth::Auto,
                &cancelled
            ),
            Err(insta360_rs::Error::Cancelled)
        ));
        let (depth, warnings) = inspect_video_bit_depth_with_cancel(
            &sequence,
            &config(),
            VideoBitDepth::Auto,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(depth, VideoBitDepth::Eight);
        assert_eq!(warnings.len(), 1);
        let exporter = Exporter::new(input.clone(), config()).unwrap();
        let path = dir.path().join(format!("{pixel}.mp4"));
        let mut options = VideoExportOptions {
            audio: AudioPolicy::Drop,
            bit_depth: VideoBitDepth::Ten,
            ..Default::default()
        };
        assert!(exporter.preflight_video(&options).is_err());
        assert!(exporter
            .export_video(&path, options.clone())
            .wait()
            .is_err());
        assert!(!path.exists());
        options.bit_depth = VideoBitDepth::Auto;
        let result = exporter.export_video(&path, options).wait().unwrap();
        assert_eq!(result.video_bit_depth, Some(VideoBitDepth::Eight));
        assert!(result.warnings.contains(&warnings[0]));
        let movie = ffmpeg_next::format::input(&path).unwrap();
        let video = movie
            .streams()
            .best(ffmpeg_next::media::Type::Video)
            .unwrap();
        let decoder = ffmpeg_next::codec::context::Context::from_parameters(video.parameters())
            .unwrap()
            .decoder()
            .video()
            .unwrap();
        assert_eq!(decoder.format(), ffmpeg_next::format::Pixel::YUV420P);
        fs::remove_file(&input.paths()[0]).unwrap();
        assert!(inspect_video_bit_depth_with_cancel(
            &sequence,
            &config(),
            VideoBitDepth::Eight,
            &AtomicBool::new(false)
        )
        .is_ok());
    }
}
