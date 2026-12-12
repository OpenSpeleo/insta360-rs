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
    // Start playback at the damaged packet (or at the origin of a healthy
    // recording). Verify that recovery lands on an original simultaneous pair
    // and eventually presents the same pixels as an independent strict seek.
    let mut playback =
        PairedPreviewReader::for_playback(&sequence, PreviewAcceleration::Software).unwrap();
    let time = |n| Duration::from_micros(micros(n, recording.fps));
    let (start, clean) = expectations
        .damage
        .as_ref()
        .map_or((0, expectations.native_frames[0].ordinal), |damage| {
            (damage.damaged_video_ordinal, damage.clean_ordinals[0])
        });
    let mut pair = playback.frame_at(time(start), cancel.clone()).unwrap();
    if expectations.damage.is_some() {
        assert!(reader.frame_at(time(start), cancel.clone()).is_err());
        assert!(pair.timestamp_micros > time(start).as_micros() as i64);
    } else {
        assert_eq!(pair.timestamp_micros, 0);
    }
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
