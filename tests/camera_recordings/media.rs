//! Check every packed stream and decode physical native lens pairs.
use super::recording_corpus::CorpusStream;
use super::*;
use std::{fs, path::Path};

pub(super) fn archive(recording: &Recording, expectations: &Sdk) {
    let output = tempfile::tempdir().unwrap();
    let report = insta360_rs::extract(
        &InputSet::discover(recording.path()).unwrap(),
        output.path(),
    )
    .unwrap();
    let manifest: Value =
        serde_json::from_reader(File::open(report.manifest_path).unwrap()).unwrap();
    let input = &manifest["inputs"][0];
    let base = output.path().join("input-00");
    let digest = |v: &Value| sha256(&fs::read(base.join(v.as_str().unwrap())).unwrap()).to_hex();
    let trailer = &input["container"]["trailer"];
    assert_eq!(trailer["valid"], true);
    assert_eq!(trailer["framing"], "v3_indexed");
    assert_eq!(digest(&trailer["raw_path"]), expectations.trailer_sha256);
    assert_eq!(
        digest(&trailer["directory"]["raw_path"]),
        expectations.directory_sha256
    );
    let records = input["container"]["records"].as_array().unwrap();
    assert_eq!(records.len(), expectations.records.len());
    for expected in &expectations.records {
        let row = records
            .iter()
            .find(|v| v["directory_index"] == expected.directory_slot)
            .unwrap();
        assert_eq!(row["id"], expected.id);
        assert_eq!(row["offset"], expected.offset);
        assert_eq!(row["format"], expected.format);
        assert_eq!(row["size"], expected.size);
        assert_eq!(row["encoding"], expected.encoding);
        assert_eq!(digest(&row["raw_path"]), expected.sha256);
        if let (1, Some(extension)) = (expected.id, &expectations.profile_extension) {
            let artifacts = row["calibration"].as_array().unwrap();
            let parent = artifacts.iter().find(|a| a["field"] == 145).unwrap();
            assert_eq!(digest(&parent["path"]), extension.sha256);
            let entries: Vec<_> = artifacts
                .iter()
                .filter(|a| a["group"].is_number())
                .collect();
            assert_eq!(entries.len(), extension.groups.len());
            let original = fs::read(base.join(parent["path"].as_str().unwrap())).unwrap();
            let mut remaining = original.as_slice();
            for (entry, group) in entries.iter().zip(&extension.groups) {
                assert_eq!(entry["group"], *group);
                let payload = fs::read(base.join(entry["path"].as_str().unwrap())).unwrap();
                // All children on this real recording have one-byte keys and lengths.
                assert_eq!(u32::from(remaining[0]), group * 8 + 2);
                assert_eq!(usize::from(remaining[1]), payload.len());
                assert_eq!(&remaining[2..2 + payload.len()], payload);
                remaining = &remaining[2 + payload.len()..];
            }
            assert!(remaining.is_empty());
        }
        let decoded = &row["decoded"];
        if let Some(fields) = &expected.decoded {
            assert_fields(decoded, fields);
        }
        if let Some(bounds) = &expected.jsonl {
            let text = fs::read_to_string(base.join(decoded["path"].as_str().unwrap())).unwrap();
            let rows: Vec<Value> = text
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(rows.len(), bounds.count);
            assert_fields(rows.first().unwrap(), &bounds.first);
            assert_fields(rows.last().unwrap(), &bounds.last);
        }
        if let Some(spec) = &expected.images {
            let images = decoded["images"].as_array().unwrap();
            assert_eq!(images.len(), spec.count);
            let size = spec.width * spec.height * 3 / 2;
            for (i, image) in images.iter().enumerate() {
                assert_eq!(image["width"], spec.width);
                assert_eq!(image["height"], spec.height);
                assert_eq!(image["size"], size);
                assert_eq!(image["pixel_format"], "nv12");
                assert_eq!(image["data_offset"], 64 + i * (size + 28));
            }
        }
    }
    check_streams(&base, &input["media"]["streams"], &recording.streams);
}

pub(super) fn native_pairs(recording: &Recording, expectations: &Sdk) {
    use ffmpeg_next::{color::Range, format::Pixel};
    use insta360_rs::{
        paired::{PairedPreviewReader, PreviewAcceleration, PreviewSelection},
        RecordingSequence,
    };
    use std::{
        sync::{atomic::AtomicBool, Arc},
        time::Duration,
    };
    let sequence =
        RecordingSequence::single(InputSet::discover(recording.path()).unwrap()).unwrap();
    let mut reader = PairedPreviewReader::new(&sequence, PreviewAcceleration::Software).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    assert!(expectations.native_frames.len() >= 2);
    for sample in expectations
        .native_frames
        .iter()
        .chain(expectations.native_frames.first())
    {
        let pair = reader
            .frame_at(
                Duration::from_micros(micros(sample.ordinal, recording.fps)),
                cancel.clone(),
            )
            .unwrap();
        for (frame, expected) in [
            (&pair.a, &sample.lens_sha256[0]),
            (&pair.b, &sample.lens_sha256[1]),
        ] {
            assert_eq!(
                (frame.width(), frame.height()),
                (recording.width, recording.height)
            );
            assert_eq!(
                frame.color_space().name(),
                Some(expectations.color_space.as_str())
            );
            assert_eq!(
                frame.color_primaries().name(),
                Some(expectations.color_primaries.as_str())
            );
            assert_eq!(
                frame.color_transfer_characteristic().name(),
                Some(expectations.color_transfer.as_str())
            );
            let range = match expectations.color_range.as_str() {
                "full" => Range::JPEG,
                "limited" => Range::MPEG,
                unknown => panic!("unknown color range {unknown}"),
            };
            assert_eq!(frame.color_range(), range);
            match expectations.pixel_format.as_str() {
                "yuv420p" => assert!(matches!(frame.format(), Pixel::YUV420P | Pixel::YUVJ420P)),
                "yuv420p10le" => assert_eq!(frame.format(), Pixel::YUV420P10LE),
                unknown => panic!("unknown pixel format {unknown}"),
            }
            let mut pixels = Vec::new();
            for row in super::preview::visible_rows(frame) {
                pixels.extend_from_slice(row);
            }
            assert_eq!(
                &sha256(&pixels).to_hex(),
                expected,
                "native ordinal {}",
                sample.ordinal
            );
        }
        let stream = videos(recording).next().unwrap();
        let [num, den] = stream.time_base;
        assert_eq!(pair.a_time_base, ffmpeg_next::Rational(num, den));
        assert_eq!(pair.b_time_base, pair.a_time_base);
        assert_eq!(
            pair.a_pts * i64::from(num) * i64::from(recording.fps[0]),
            sample.ordinal as i64 * i64::from(den) * i64::from(recording.fps[1])
        );
        assert_eq!(pair.a_pts, pair.b_pts);
    }
    // Playback and independent seeking must preserve identical native pairs.
    let mut playback =
        PairedPreviewReader::for_playback(&sequence, PreviewAcceleration::Software).unwrap();
    let time = |n| Duration::from_micros(micros(n, recording.fps));
    let clean = expectations.native_frames[0].ordinal;
    let mut pair = playback.frame_at(Duration::ZERO, cancel.clone()).unwrap();
    assert_eq!(pair.timestamp_micros, 0);
    let reference = reader.frame_at(time(clean), cancel.clone()).unwrap();
    while pair.timestamp_micros < reference.timestamp_micros {
        let previous = pair.timestamp_micros;
        assert_eq!(pair.a_pts, pair.b_pts);
        playback.prefetch_next(cancel.clone()).unwrap();
        pair = playback.next_pair(cancel.clone()).unwrap().unwrap();
        assert!(pair.timestamp_micros > previous);
    }
    super::preview::assert_same_selected_pair(&pair, &reference);
    drop(playback);
    drop(reader);
    check_scaled_lens_colors(&sequence, reference, expectations);

    // Compare forward selection and an independent seek on the host decoder.
    // A prefetched pair and the selected pair can each transfer two lenses.
    let first = expectations.native_frames[0].ordinal;
    let last = expectations.native_frames[1].ordinal;
    let advance = u32::try_from(last - first).unwrap().try_into().unwrap();
    let mut reader = PairedPreviewReader::new(&sequence, PreviewAcceleration::Auto).unwrap();
    reader.frame_at(time(first), cancel.clone()).unwrap();
    let before = reader.decode_stats();
    reader.prefetch_next(cancel.clone()).unwrap();
    reader.prefetch_next(cancel.clone()).unwrap();
    let selected = reader
        .next_selected_pair(
            PreviewSelection {
                advance,
                not_before: None,
            },
            cancel.clone(),
        )
        .unwrap()
        .unwrap();
    let after = reader.decode_stats();
    assert_eq!(after.validated_pairs - before.validated_pairs, last - first);
    assert_eq!(after.materialized_pairs - before.materialized_pairs, 1);
    assert_eq!(after.speculative_pairs - before.speculative_pairs, 1);
    assert!(after.hardware_transfer_attempts - before.hardware_transfer_attempts <= 4);
    let sought = reader.frame_at(time(last), cancel.clone()).unwrap();
    super::preview::assert_same_selected_pair(&selected, &sought);
    drop(selected);

    // A clock at the end of the clip must not consume the remaining footage
    // when the host budgets exactly the interval between the catalogued pairs.
    reader.frame_at(time(first), cancel.clone()).unwrap();
    let before = reader.decode_stats();
    let bounded = reader
        .next_selected_pair_bounded(
            PreviewSelection {
                not_before: Some(sequence.duration),
                ..PreviewSelection::default()
            },
            advance,
            cancel,
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        reader.decode_stats().validated_pairs - before.validated_pairs,
        last - first
    );
    super::preview::assert_same_selected_pair(&bounded, &sought);
}

// Independent FFmpeg reference using the capture's catalogued layout and range.
fn check_scaled_lens_colors(
    sequence: &insta360_rs::RecordingSequence,
    mut pair: insta360_rs::FramePair,
    expectations: &Sdk,
) {
    use ffmpeg_next::{
        format::Pixel,
        frame::Video,
        software::scaling::{Context, Flags},
    };
    use insta360_rs::{media::NativeColorProcessor, ColorConversion};
    let mut processor = NativeColorProcessor::new(
        sequence.clone(),
        ColorConversion::Preserve,
        Default::default(),
    )
    .unwrap();
    let images = processor
        .process(&pair, Some(128), &Default::default())
        .unwrap();
    let matrix = match expectations.color_space.as_str() {
        "bt709" => ffmpeg_next::ffi::SWS_CS_ITU709,
        "bt470bg" | "smpte170m" => ffmpeg_next::ffi::SWS_CS_ITU601,
        "bt2020nc" => ffmpeg_next::ffi::SWS_CS_BT2020,
        "smpte240m" => ffmpeg_next::ffi::SWS_CS_SMPTE240M,
        "fcc" => ffmpeg_next::ffi::SWS_CS_FCC,
        other => panic!("no independent scaler reference for {other}"),
    };
    let layout: Pixel = expectations.pixel_format.parse().unwrap();
    for (source, actual) in [&mut pair.a, &mut pair.b].into_iter().zip(images) {
        // Both labels describe the same plane storage, already checked above.
        source.set_format(layout);
        let mut scaler = Context::get(
            layout,
            source.width(),
            source.height(),
            Pixel::RGB24,
            actual.width(),
            actual.height(),
            Flags::BILINEAR,
        )
        .unwrap();
        // SAFETY: the scaler is exclusively borrowed and FFmpeg owns the static matrix.
        let status = unsafe {
            let matrix = ffmpeg_next::ffi::sws_getCoefficients(matrix);
            ffmpeg_next::ffi::sws_setColorspaceDetails(
                scaler.as_mut_ptr(),
                matrix,
                i32::from(expectations.color_range == "full"),
                matrix,
                1,
                0,
                1 << 16,
                1 << 16,
            )
        };
        assert!(status >= 0);
        let mut rgb = Video::new(Pixel::RGB24, actual.width(), actual.height());
        scaler.run(source, &mut rgb).unwrap();
        for (expected, actual) in super::preview::visible_rows(&rgb)
            .zip(actual.as_rgb8().chunks_exact(actual.width() as usize * 3))
        {
            assert_eq!(actual, expected);
        }
    }
}

fn check_streams(base: &Path, streams: &Value, expected: &[CorpusStream]) {
    let digest =
        |value: &Value| sha256(&fs::read(base.join(value.as_str().unwrap())).unwrap()).to_hex();
    let streams = streams.as_array().unwrap();
    assert_eq!(streams.len(), expected.len());
    for (stream, expected) in streams.iter().zip(expected) {
        let tag: [u8; 4] = expected.codec_tag.as_bytes().try_into().unwrap();
        assert_eq!(stream["type"], expected.kind);
        assert_eq!(stream["codec"]["tag"], u32::from_le_bytes(tag));
        assert_eq!(stream["time_base"]["numerator"], expected.time_base[0]);
        assert_eq!(stream["time_base"]["denominator"], expected.time_base[1]);
        assert_eq!(stream["packet_count"], expected.packets);
        assert_eq!(digest(&stream["packet_payload"]), expected.payload_sha256);
        assert_eq!(digest(&stream["extradata"]), expected.extradata_sha256);
        let rows = fs::read_to_string(base.join(stream["packet_index"].as_str().unwrap())).unwrap();
        let mut clocks = Vec::new();
        let mut offset = 0_u64;
        for (n, row) in rows.lines().enumerate() {
            let row: Value = serde_json::from_str(row).unwrap();
            assert_eq!(row["packet"], n);
            assert_eq!(row["offset"], offset);
            for field in ["pts", "dts", "duration", "size"] {
                clocks.extend(row[field].as_i64().unwrap().to_le_bytes());
            }
            offset += row["size"].as_u64().unwrap();
        }
        assert_eq!(sha256(&clocks).to_hex(), expected.timing_sha256);
        assert_eq!(
            offset,
            fs::metadata(base.join(stream["packet_payload"].as_str().unwrap()))
                .unwrap()
                .len()
        );
    }
}

#[cfg(feature = "ai-stitching")]
#[test]
#[ignore = "requires hydrated recording corpus"]
fn lfs_enhancements_render_adjacent_native_pairs_and_reset_for_stills() {
    use insta360_rs::{
        media::RecordingFrameRenderer,
        paired::{PairedPreviewReader, PreviewAcceleration},
        EquirectangularProjection, ProcessingBackend, RecordingSequence, RollingShutterCorrection,
        Stabilization, StitchConfig,
    };
    use std::{
        sync::{atomic::AtomicBool, Arc},
        time::Duration,
    };

    for_each_recording(|recording| {
        let sequence =
            RecordingSequence::single(InputSet::discover(recording.path()).unwrap()).unwrap();
        let mut reader =
            PairedPreviewReader::new(&sequence, PreviewAcceleration::Software).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let first = sdk(recording).native_frames[0].ordinal;
        let read = |ordinal| Duration::from_micros(micros(ordinal, recording.fps));
        let pair = reader.frame_at(read(first), cancel.clone()).unwrap();
        let next = reader.frame_at(read(first + 1), cancel.clone()).unwrap();
        let projection = EquirectangularProjection {
            width: 512,
            height: 256,
        };
        let renderer = |color_plus, deflicker| {
            RecordingFrameRenderer::new(
                sequence.clone(),
                StitchConfig {
                    backend: ProcessingBackend::Cpu,
                    stabilization: Stabilization::Off,
                    rolling_shutter: RollingShutterCorrection::Off,
                    color_plus,
                    deflicker,
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let baseline = renderer(false, false)
            .render(&pair, projection, &cancel)
            .unwrap();
        let mut enhanced = renderer(true, true);
        let first = enhanced
            .render_continuous(&pair, projection, &cancel)
            .unwrap();
        assert!(baseline.frame.as_rgb8() != first.frame.as_rgb8());
        let second = enhanced
            .render_continuous(&next, projection, &cancel)
            .unwrap();
        assert!(second.frame.as_rgb8() != first.frame.as_rgb8());
        let still = enhanced.render(&pair, projection, &cancel).unwrap();
        assert!(still.frame.as_rgb8() == first.frame.as_rgb8());
    });
}

#[test]
#[ignore = "requires hydrated recording corpus"]
fn lfs_ten_bit_video_export_preserves_native_precision_when_available() {
    use ffmpeg_next::{codec, format, media};
    use insta360_rs::{
        EquirectangularProjection, ExportEvent, Exporter, RollingShutterCorrection, Stabilization,
        StitchConfig, VideoBitDepth, VideoExportOptions,
    };
    use std::time::Duration;

    for_each_recording(|recording| {
        let native = sdk(recording).pixel_format == "yuv420p10le";
        let output = tempfile::tempdir().unwrap();
        let path = output.path().join("panorama.mp4");
        let exporter = Exporter::new(
            InputSet::discover(recording.path()).unwrap(),
            StitchConfig {
                stabilization: Stabilization::Off,
                rolling_shutter: RollingShutterCorrection::Off,
                ..Default::default()
            },
        )
        .unwrap();
        let options = VideoExportOptions {
            projection: Some(EquirectangularProjection {
                width: 512,
                height: 256,
            }),
            duration: Some(Duration::from_millis(160)),
            ..Default::default()
        };
        let preflight = exporter.preflight_video(&options).unwrap();
        if !native {
            assert_eq!(preflight.bit_depth, VideoBitDepth::Eight);
            return;
        }
        let job = exporter.export_video(&path, options);
        let mut encoder = None;
        let mut fallback = false;
        while let Some(event) = job.recv_event_timeout(Duration::from_secs(60)) {
            match event {
                ExportEvent::EncoderSelected(report) => encoder = Some(report),
                ExportEvent::Warning(message) if message.contains("8-bit") => fallback = true,
                _ => {}
            }
        }
        let result = job.wait().unwrap();
        assert!(result.frames_written > 0);
        let encoder = encoder.expect("encoder selected");
        eprintln!(
            "{} encoded with {} at {:?} bits",
            recording.id, encoder.name, encoder.bit_depth
        );
        assert_eq!(result.video_bit_depth, Some(encoder.bit_depth));
        assert_eq!(
            encoder.audio_tracks,
            recording
                .streams
                .iter()
                .filter(|stream| stream.kind == "audio")
                .count()
        );
        let input = format::input(&path).unwrap();
        assert_eq!(
            input.streams().best(media::Type::Audio).is_some(),
            encoder.audio_tracks != 0
        );
        let stream = input.streams().best(media::Type::Video).unwrap();
        let decoder = codec::context::Context::from_parameters(stream.parameters())
            .unwrap()
            .decoder()
            .video()
            .unwrap();
        match encoder.bit_depth {
            VideoBitDepth::Ten => {
                assert_eq!(preflight.bit_depth, VideoBitDepth::Ten);
                assert!(!fallback);
                assert_eq!(decoder.format(), format::Pixel::YUV420P10LE);
            }
            VideoBitDepth::Eight => {
                assert!(fallback, "downconversion requires a warning");
                assert_eq!(decoder.format(), format::Pixel::YUV420P);
            }
            VideoBitDepth::Auto => panic!("unresolved encoder precision"),
        }
    });
}

/// Construct malformed packet and telemetry inputs without changing the corpus.
pub(super) fn malformed_x4_copy(directory: &Path) -> std::path::PathBuf {
    use std::io::{Seek, SeekFrom, Write};

    let destination = recording_corpus::x4_with_invalid_gyro(directory);
    ffmpeg_next::init().unwrap();
    let mut input = ffmpeg_next::format::input(&destination).unwrap();
    let video_streams = input
        .streams()
        .filter(|stream| stream.parameters().medium() == ffmpeg_next::media::Type::Video)
        .map(|stream| stream.index())
        .collect::<std::collections::BTreeSet<_>>();
    let mut packets = std::collections::BTreeMap::new();
    for (stream, packet) in input.packets() {
        if video_streams.contains(&stream.index()) {
            packets
                .entry(stream.index())
                .or_insert((packet.position(), packet.size()));
        }
        if packets.len() == video_streams.len() {
            break;
        }
    }
    assert_eq!(packets.len(), 2);
    drop(input);
    let mut output = fs::OpenOptions::new()
        .write(true)
        .open(&destination)
        .unwrap();
    for (position, size) in packets.into_values() {
        output
            .seek(SeekFrom::Start(position.try_into().unwrap()))
            .unwrap();
        output.write_all(&vec![0; size]).unwrap();
    }
    destination
}

#[test]
#[ignore = "requires hydrated recording corpus"]
fn lfs_x4_corrupted_gop_playback_recovers_exact_native_pairs() {
    use insta360_rs::{
        media::ChapterMotionMetadata,
        paired::{PairedPreviewReader, PreviewAcceleration},
        RecordingSequence,
    };
    use std::sync::{atomic::AtomicBool, Arc};
    use std::time::Duration;

    let directory = tempfile::tempdir().unwrap();
    let path = malformed_x4_copy(directory.path());
    let sequence = RecordingSequence::single(InputSet::discover(&path).unwrap()).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let mut strict = PairedPreviewReader::new(&sequence, PreviewAcceleration::Software).unwrap();
    assert!(strict.frame_at(Duration::ZERO, cancel.clone()).is_err());
    let mut playback =
        PairedPreviewReader::for_playback(&sequence, PreviewAcceleration::Software).unwrap();
    let recovered = playback.frame_at(Duration::ZERO, cancel.clone()).unwrap();
    assert!(recovered.timestamp_micros > 0);
    let original = RecordingSequence::single(
        InputSet::discover(recording_corpus::recording_path("x4")).unwrap(),
    )
    .unwrap();
    let mut reference = PairedPreviewReader::new(&original, PreviewAcceleration::Software).unwrap();
    let expected = reference
        .frame_at(
            Duration::from_micros(recovered.timestamp_micros.try_into().unwrap()),
            cancel,
        )
        .unwrap();
    super::preview::assert_same_selected_pair(&recovered, &expected);

    let chapter = ChapterMotionMetadata::open(&sequence.chapters[0], None).unwrap();
    assert!(!chapter.source_coverage_complete());
    let presentation = InsvReader::new(File::open(path).unwrap())
        .unwrap()
        .video_presentation_timestamps()
        .unwrap();
    let segment = |ordinal| {
        chapter
            .capture_timing(0, presentation[0][ordinal])
            .unwrap()
            .imu_segment_id
    };
    assert_ne!(segment(0), segment(303));
}

/// Measure displacement before blending, exposure correction or stabilization.
/// The full-range luma plane avoids color conversion differences between decoders.
#[test]
#[ignore = "real camera qualification"]
fn lfs_x4_air_vertical_seam_alignment() {
    use insta360_rs::{
        paired::{PairedPreviewReader, PreviewAcceleration},
        stitch::diagnostics,
        EquirectangularProjection, LensFrame, RecordingSequence,
    };
    use std::{
        sync::{atomic::AtomicBool, Arc},
        time::Duration,
    };

    let recording = recording_corpus::recordings()
        .into_iter()
        .find(|entry| entry.id == "x4-air")
        .unwrap();
    let sequence =
        RecordingSequence::single(InputSet::discover(recording.path()).unwrap()).unwrap();
    let calibration = CalibrationResolver::default()
        .resolve_metadata(
            &sequence.chapters[0].inspection.metadata,
            &OpticalConfig::default(),
            OffsetSource::Current,
        )
        .unwrap();
    let mut reader = PairedPreviewReader::new(&sequence, PreviewAcceleration::Software).unwrap();
    let projection = EquirectangularProjection {
        width: 1920,
        height: 960,
    };
    let mut measurements = Vec::new();
    for ordinal in [36, 195] {
        let time = micros(ordinal, recording.fps);
        let pair = reader
            .frame_at(
                Duration::from_micros(time),
                Arc::new(AtomicBool::new(false)),
            )
            .unwrap();
        assert_eq!(pair.timestamp_micros, time as i64);
        let frames = [&pair.a, &pair.b].map(|f| {
            assert!(matches!(
                f.format(),
                ffmpeg_next::format::Pixel::YUV420P | ffmpeg_next::format::Pixel::YUVJ420P
            ));
            let rgb = f
                .data(0)
                .chunks_exact(f.stride(0))
                .take(f.height() as usize)
                .flat_map(|row| row[..f.width() as usize].iter().flat_map(|&y| [y; 3]))
                .collect();
            LensFrame::new(f.width(), f.height(), rgb).unwrap()
        });
        let views = diagnostics::inspect(&frames, &calibration, projection).unwrap();
        let [a, b] = views.projected.each_ref().map(|p| p.as_rgb8());
        let width = projection.width as i32;
        for column in [width / 4, 3 * width / 4] {
            let (dy, score) = vertical_displacement(a, b, width, column);
            measurements.push((ordinal, column, dy, score));
        }
    }
    eprintln!("Seams (ordinal, column, vertical shift, correlation): {measurements:?}");
    assert!(measurements
        .iter()
        .all(|&(_, _, dy, score)| dy.abs() <= 1 && score >= 0.85));
}

// Search both axes so horizontal scene parallax cannot masquerade as a vertical step.
// Use zero-mean normalized correlation on the same 18 x 232 patch at every shift.
fn vertical_displacement(a: &[u8], b: &[u8], width: i32, column: i32) -> (i32, f64) {
    let pixel = |image: &[u8], x: i32, y: i32| f64::from(image[((y * width + x) * 3) as usize]);
    let rows = 364..596;
    let columns = column - 9..column + 9;
    let n = (rows.len() * columns.len()) as f64;
    let mut best = (0, f64::NEG_INFINITY);
    for dy in -14..=14 {
        for dx in -7..=7 {
            let (mut sa, mut sb, mut aa, mut bb, mut ab) = (0., 0., 0., 0., 0.);
            for y in rows.clone() {
                for x in columns.clone() {
                    let l = pixel(a, x, y);
                    let r = pixel(b, x + dx, y + dy);
                    sa += l;
                    sb += r;
                    aa += l * l;
                    bb += r * r;
                    ab += l * r;
                }
            }
            let score = (n * ab - sa * sb) / ((n * aa - sa * sa) * (n * bb - sb * sb)).sqrt();
            if score > best.1 {
                best = (dy, score);
            }
        }
    }
    best
}
