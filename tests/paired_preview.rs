#![cfg(feature = "media")]

#[path = "common/preview.rs"]
mod preview;

use preview::assert_same_selected_pair;
use std::fs::OpenOptions;
use std::io::Write;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use insta360_rs::paired::{PairedPreviewReader, PreviewAcceleration, PreviewSelection};
use insta360_rs::{InputSet, PairedReader, RecordingSequence};

fn varint(output: &mut Vec<u8>, mut value: u64) {
    while value >= 128 {
        output.push(value as u8 | 128);
        value >>= 7;
    }
    output.push(value as u8);
}

fn original(dir: &Path, name: &str, b_frames: bool, missing_b: bool) -> PathBuf {
    original_with_offset(dir, name, b_frames, missing_b, "0")
}

fn original_with_offset(
    dir: &Path,
    name: &str,
    b_frames: bool,
    missing_b: bool,
    offset: &str,
) -> PathBuf {
    original_with_pattern(dir, name, b_frames, missing_b, offset, false, "1")
}

fn original_with_pattern(
    dir: &Path,
    name: &str,
    b_frames: bool,
    missing_b: bool,
    offset: &str,
    gaps: bool,
    duration: &str,
) -> PathBuf {
    let path = dir.join(format!("{name}.insv"));
    let mut command = std::process::Command::new("ffmpeg");
    command.args([
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        &format!("testsrc2=size=64x64:rate=30:duration={duration}"),
        "-f",
        "lavfi",
        "-i",
        &format!("testsrc2=size=64x64:rate=30:duration={duration},hue=h=90"),
    ]);
    if gaps {
        command.args([
            "-filter_complex",
            "[0:v]select='not(between(n,5,15))'[a];[1:v]select='not(between(n,5,15))'[b]",
            "-map",
            "[a]",
            "-map",
            "[b]",
            "-fps_mode",
            "passthrough",
        ]);
    } else if missing_b {
        command.args([
            "-filter_complex",
            "[1:v]select='not(eq(n,5))'[b]",
            "-map",
            "0:v",
            "-map",
            "[b]",
            "-fps_mode",
            "passthrough",
        ]);
    } else {
        command.args(["-map", "0:v", "-map", "1:v"]);
    }
    let result = command
        .args([
            "-c:v",
            "mpeg4",
            "-g",
            "6",
            "-bf",
            if b_frames { "2" } else { "0" },
            "-threads",
            "1",
            "-output_ts_offset",
            offset,
            "-f",
            "mp4",
        ])
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let mut metadata = vec![18, 11];
    metadata.extend(b"Insta360 X5");
    for (tag, value) in [(80, 2), (131, 3)] {
        varint(&mut metadata, tag * 8);
        varint(&mut metadata, value);
    }
    let mut payload = metadata.clone();
    payload.extend([1, 1]);
    payload.extend((metadata.len() as u32).to_le_bytes());
    let mut index = vec![0u8; 20];
    index[10] = 1;
    index[11] = 1;
    index[12..16].copy_from_slice(&(metadata.len() as u32).to_le_bytes());
    payload.extend(&index);
    payload.extend([0, 0]);
    payload.extend((index.len() as u32).to_le_bytes());
    payload.extend([0u8; 32]);
    payload.extend(((payload.len() + 40) as u32).to_le_bytes());
    payload.extend(3u32.to_le_bytes());
    payload.extend(b"8db42d694ccc418790edff439fe026bf");
    let mut file = OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(&((payload.len() + 8) as u32).to_be_bytes())
        .unwrap();
    file.write_all(b"inst").unwrap();
    file.write_all(&payload).unwrap();
    path
}

fn cancel() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

#[test]
fn random_access_preserves_every_native_pair_and_pixel_with_and_without_b_frames() {
    for b_frames in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = original(dir.path(), "reference", b_frames, false);
        let sequence = RecordingSequence::single(InputSet::new(vec![path]).unwrap()).unwrap();
        let mut reference = PairedReader::open(&sequence, Duration::ZERO).unwrap();
        let mut expected = Vec::new();
        while let Some(pair) = reference.next_pair(&cancel()).unwrap() {
            expected.push(pair);
        }
        assert_eq!(expected.len(), 30);
        for policy in [PreviewAcceleration::Software, PreviewAcceleration::Auto] {
            let mut preview = PairedPreviewReader::new(&sequence, policy).unwrap();
            // Adjacent, backward, repeated, GOP-edge and EOF-drain positions.
            for index in [0, 1, 2, 17, 16, 7, 6, 29, 28, 0, 0, 5, 4, 3, 12, 11] {
                let target = Duration::from_micros(
                    expected[index].timestamp_micros.saturating_sub(1).max(0) as u64,
                );
                let actual = preview.frame_at(target, cancel()).unwrap();
                assert_eq!(
                    actual.identity(),
                    expected[index].identity(),
                    "index={index}, B={b_frames}, policy={policy:?}"
                );
                for (actual, expected) in [
                    (&actual.a, &expected[index].a),
                    (&actual.b, &expected[index].b),
                ] {
                    assert_eq!(actual.format(), expected.format());
                    for plane in 0..actual.planes() {
                        assert_eq!(actual.data(plane), expected.data(plane));
                    }
                }
            }
        }
    }
}

#[test]
fn ranged_decoding_preserves_exact_pairs_and_reordered_references() {
    for reordered in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = original_with_offset(dir.path(), "range", reordered, false, "0.2");
        let sequence = RecordingSequence::single(InputSet::new(vec![path]).unwrap()).unwrap();
        let mut whole = PairedReader::open(&sequence, Duration::ZERO).unwrap();
        let mut pairs = Vec::new();
        while let Some(pair) = whole.next_pair(&cancel()).unwrap() {
            pairs.push(pair);
        }
        assert_eq!(pairs.len(), 30);
        for (start, end) in [
            (0, 33_333_333),
            (0, 33_333_334),
            (33_333_334, 66_666_666),
            (33_333_334, 66_666_667),
            (100_000_000, 200_000_000),
            (533_333_333, 700_000_001),
            (966_666_666, 2_000_000_000),
        ] {
            let mut reader = PairedReader::open_range(
                &sequence,
                Duration::from_nanos(start),
                Duration::from_nanos(end),
            )
            .unwrap();
            for (index, expected) in pairs.iter().enumerate() {
                let tick = index as u64 * 1_000_000_000;
                if !(start * 30..end * 30).contains(&tick) {
                    continue;
                }
                let actual = reader.next_pair(&cancel()).unwrap().unwrap();
                assert_same_selected_pair(&actual, expected);
            }
            assert!(reader.next_pair(&cancel()).unwrap().is_none());
            assert!(reader.next_pair(&cancel()).unwrap().is_none());
        }
    }
}

#[test]
fn ranged_decoding_enforces_the_selected_end_even_at_the_chapter_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let path = original(dir.path(), "chapter", true, false);
    let mut sequence = RecordingSequence::single(InputSet::new(vec![path]).unwrap()).unwrap();
    // A recording can declare a shorter chapter than the available packets.
    let end = Duration::from_millis(500);
    sequence.chapters[0].duration = end;
    sequence.duration = end;
    let mut limited = PairedReader::open_range(&sequence, Duration::ZERO, end).unwrap();
    let mut whole = PairedReader::open(&sequence, Duration::ZERO).unwrap();
    for _ in 0..15 {
        let expected = whole.next_pair(&cancel()).unwrap().unwrap();
        let actual = limited.next_pair(&cancel()).unwrap().unwrap();
        assert_same_selected_pair(&actual, &expected);
    }
    assert!(limited.next_pair(&cancel()).unwrap().is_none());
    assert_eq!(
        whole
            .next_pair(&cancel())
            .unwrap()
            .unwrap()
            .timestamp_micros,
        500_000
    );
    assert!(PairedReader::open_range(&sequence, end, end).is_err());
}

#[test]
fn fractional_chapter_seek_preserves_exact_eligibility() {
    let dir = tempfile::tempdir().unwrap();
    let first = original_with_pattern(dir.path(), "first", false, false, "0", false, "0.96");
    let second = original(dir.path(), "second", false, false);
    let mut sequence = RecordingSequence::single(InputSet::new(vec![first]).unwrap()).unwrap();
    let mut next = RecordingSequence::single(InputSet::new(vec![second]).unwrap())
        .unwrap()
        .chapters
        .remove(0);
    assert_eq!(sequence.duration, Duration::from_nanos(966_666_667));
    next.timeline_start = sequence.duration;
    sequence.duration += next.duration;
    sequence.chapters.push(next);
    let mut preview = PairedPreviewReader::new(&sequence, PreviewAcceleration::Software).unwrap();
    // 29/30 + 1/30 seconds. Truncating the first chapter to micros and
    // rounding the relative timestamp gives 999999, despite an eligible pair.
    for ordinal in [1_i64, 2] {
        let target = Duration::from_nanos(1_000_000_000 + (ordinal - 1) as u64);
        let selected = preview.frame_at(target, cancel()).unwrap();
        assert_eq!(selected.chapter_index, 1);
        assert_eq!(
            selected.a_pts * i64::from(selected.a_time_base.numerator()) * 30,
            ordinal * i64::from(selected.a_time_base.denominator())
        );
        let serial = PairedReader::open(&sequence, target)
            .unwrap()
            .next_pair(&cancel())
            .unwrap()
            .unwrap();
        assert_eq!(selected.identity(), serial.identity());
        assert_eq!(selected.a.data(0), serial.a.data(0));
        preview.prefetch_next(cancel()).unwrap();
        let reopened = preview.seek_exact_pair(&selected, cancel()).unwrap();
        assert_eq!(reopened.identity(), selected.identity());
        let mut exact = PairedReader::open_at_pair(&sequence, selected.identity()).unwrap();
        assert_eq!(
            exact.next_pair(&cancel()).unwrap().unwrap().identity(),
            selected.identity()
        );
        assert_eq!(
            preview.next_pair(cancel()).unwrap().unwrap().identity(),
            exact.next_pair(&cancel()).unwrap().unwrap().identity()
        );
    }
}

#[test]
fn chapter_switches_and_reverse_track_order_keep_exact_camera_identity() {
    let dir = tempfile::tempdir().unwrap();
    let first = original(dir.path(), "first", true, false);
    let second = original(dir.path(), "second", false, false);
    let mut sequence = RecordingSequence::single(InputSet::new(vec![first]).unwrap()).unwrap();
    let mut next = RecordingSequence::single(InputSet::new(vec![second]).unwrap())
        .unwrap()
        .chapters
        .remove(0);
    next.timeline_start = sequence.duration;
    next.inspection.metadata.reverse_video_track_order = Some(true);
    sequence.duration += next.duration;
    sequence.chapters.push(next);
    let mut preview = PairedPreviewReader::new(&sequence, PreviewAcceleration::Software).unwrap();
    for micros in [1_000_000, 0, 1_400_000, 400_000] {
        let target = Duration::from_micros(micros);
        let expected = PairedReader::open(&sequence, target)
            .unwrap()
            .next_pair(&cancel())
            .unwrap()
            .unwrap();
        let actual = preview.frame_at(target, cancel()).unwrap();
        assert_eq!(actual.identity(), expected.identity());
        assert_eq!(
            actual.identity().recording_ordinal(&sequence).unwrap(),
            Some(micros * 30 / 1_000_000)
        );
        assert_eq!(actual.a.data(0), expected.a.data(0));
        assert_eq!(actual.b.data(0), expected.b.data(0));
    }
}

#[test]
fn fractional_nonzero_origin_keeps_the_first_native_pair() {
    let dir = tempfile::tempdir().unwrap();
    let path = original_with_offset(dir.path(), "offset", false, false, "0.067");
    let sequence = RecordingSequence::single(InputSet::new(vec![path.clone()]).unwrap()).unwrap();
    let input = ffmpeg_next::format::input(&path).unwrap();
    let stream = input.stream(0).unwrap();
    let expected_pts = stream.start_time();
    // The generated origin is between microseconds and rounds upwards.
    assert_ne!(
        (expected_pts * 1_000_000) % i64::from(stream.time_base().denominator()),
        0
    );
    let pair = PairedReader::open(&sequence, Duration::ZERO)
        .unwrap()
        .next_pair(&cancel())
        .unwrap()
        .unwrap();
    assert_eq!(
        pair.a_pts, expected_pts,
        "serial reader must retain the first source frame"
    );
    let mut preview = PairedPreviewReader::new(&sequence, PreviewAcceleration::Software).unwrap();
    let pair = preview.frame_at(Duration::ZERO, cancel()).unwrap();
    assert_eq!(
        pair.a_pts, expected_pts,
        "preview must retain the first source frame"
    );
    assert_eq!(pair.timestamp_micros, 0);
    assert_eq!(
        pair.identity().recording_ordinal(&sequence).unwrap(),
        Some(0)
    );
    let time_base = stream.time_base();
    drop(input);
    let mut source = ffmpeg_next::format::input(&path).unwrap();
    let mut original_pts = source
        .packets()
        .filter(|(stream, _)| stream.index() == 0)
        .map(|(_, packet)| packet.pts().unwrap())
        .collect::<Vec<_>>();
    original_pts.sort_unstable();
    assert_eq!(original_pts.len(), 30);
    let mut serial = PairedReader::open(&sequence, Duration::ZERO).unwrap();
    for pts in &original_pts {
        assert_eq!(serial.next_pair(&cancel()).unwrap().unwrap().a_pts, *pts);
    }
    assert!(serial.next_pair(&cancel()).unwrap().is_none());
    // Deterministic repeated, forward and backward seeks use independently
    // demuxed source PTS, with no serial-reader-derived timing expectations.
    for iteration in 0..512 {
        let index = (iteration * 17) % original_pts.len();
        let relative_ns = (original_pts[index] - expected_pts) as u128
            * time_base.numerator() as u128
            * 1_000_000_000
            / time_base.denominator() as u128;
        let target = Duration::from_nanos(relative_ns as u64);
        assert_eq!(
            preview.frame_at(target, cancel()).unwrap().a_pts,
            original_pts[index]
        );
        if iteration % 31 == 0 {
            assert!(matches!(
                preview.frame_at(target, Arc::new(AtomicBool::new(true))),
                Err(insta360_rs::Error::Cancelled)
            ));
        }
    }
    for (nanos, index) in [(33_333_200, 1), (33_333_333, 1), (33_333_334, 2)] {
        let mut reader = PairedReader::open(&sequence, Duration::ZERO).unwrap();
        let _ = reader.next_pair(&cancel()).unwrap().unwrap();
        let pair = reader.next_pair(&cancel()).unwrap().unwrap();
        let target = Duration::from_nanos(nanos);
        assert_eq!(reader.pair_before_time(&pair, target).unwrap(), index == 2);
        preview.frame_at(Duration::ZERO, cancel()).unwrap();
        let next = preview
            .next_selected_pair(
                PreviewSelection {
                    not_before: Some(target),
                    ..Default::default()
                },
                cancel(),
            )
            .unwrap()
            .unwrap();
        assert_eq!(next.a_pts, original_pts[index]);
    }
    // One nanosecond after the exact fractional first-frame interval must
    // select the following frame even though both requests truncate to 33333us.
    let after_first_interval = Duration::from_nanos(33_333_334);
    assert_eq!(
        preview
            .frame_at(after_first_interval, cancel())
            .unwrap()
            .a_pts,
        original_pts[2]
    );
    assert_eq!(
        PairedReader::open(&sequence, after_first_interval)
            .unwrap()
            .next_pair(&cancel())
            .unwrap()
            .unwrap()
            .a_pts,
        original_pts[2]
    );
}

#[test]
fn preview_advances_to_the_next_chapter_after_the_last_presented_frame() {
    let dir = tempfile::tempdir().unwrap();
    let path = original(dir.path(), "boundary", true, false);
    let mut sequence = RecordingSequence::single(InputSet::new(vec![path]).unwrap()).unwrap();
    let mut second = sequence.chapters[0].clone();
    second.timeline_start = sequence.duration;
    sequence.duration += second.duration;
    sequence.chapters.push(second);
    let mut preview = PairedPreviewReader::new(&sequence, PreviewAcceleration::Software).unwrap();
    let pair = preview
        .frame_at(Duration::from_millis(990), cancel())
        .unwrap();
    assert_eq!(pair.chapter_index, 1);
    assert_eq!(pair.timestamp_micros, 1_000_000);
    for iteration in 0..64 {
        let time = if iteration % 2 == 0 {
            Duration::ZERO
        } else {
            Duration::from_millis(990)
        };
        let pair = preview.frame_at(time, cancel()).unwrap();
        assert_eq!(pair.chapter_index, iteration % 2);
    }
    assert!(preview
        .frame_at(Duration::from_millis(1990), cancel())
        .is_err());
    let mut reference = PairedReader::open(&sequence, Duration::from_millis(1900)).unwrap();
    let mut last = reference.next_pair(&cancel()).unwrap().unwrap();
    while let Some(next) = reference.next_pair(&cancel()).unwrap() {
        last = next;
    }
    for time in [
        Duration::from_millis(1990),
        sequence.duration,
        Duration::MAX,
    ] {
        let before = preview.decode_stats().materialized_pairs;
        let selected = preview.seek_pair_or_last(time, cancel()).unwrap();
        assert_eq!(selected.identity(), last.identity());
        assert_eq!(preview.decode_stats().materialized_pairs, before + 1);
        assert!(preview.next_pair(cancel()).unwrap().is_none());
        assert!(preview.seek_pair(time, cancel()).unwrap().is_none());
    }
    assert!(matches!(
        preview.seek_pair_or_last(sequence.duration, Arc::new(AtomicBool::new(true))),
        Err(insta360_rs::Error::Cancelled)
    ));
    assert_eq!(
        preview
            .seek_pair_or_last(Duration::from_millis(990), cancel())
            .unwrap()
            .chapter_index,
        1
    );
    assert_eq!(
        preview
            .frame_at(Duration::ZERO, cancel())
            .unwrap()
            .timestamp_micros,
        0
    );
}

#[test]
fn continuous_preview_matches_every_original_pair_and_drains_chapters() {
    let dir = tempfile::tempdir().unwrap();
    for b_frames in [false, true] {
        let path = original(
            dir.path(),
            &format!("continuous-{b_frames}"),
            b_frames,
            false,
        );
        let mut sequence = RecordingSequence::single(InputSet::new(vec![path]).unwrap()).unwrap();
        let mut second = sequence.chapters[0].clone();
        second.timeline_start = sequence.duration;
        sequence.duration += second.duration;
        sequence.chapters.push(second);
        let mut expected = PairedReader::open(&sequence, Duration::ZERO).unwrap();
        let mut actual =
            PairedPreviewReader::new(&sequence, PreviewAcceleration::Software).unwrap();
        let mut count = 0;
        while let Some(pair) = expected.next_pair(&cancel()).unwrap() {
            // Repeated lookahead requests must still advance by exactly one pair.
            actual.prefetch_next(cancel()).unwrap();
            actual.prefetch_next(cancel()).unwrap();
            let preview = actual
                .next_pair(cancel())
                .unwrap()
                .expect("matching original pair");
            assert_eq!(preview.identity(), pair.identity());
            assert_eq!(preview.timestamp_micros, pair.timestamp_micros);
            for (left, right) in [(&preview.a, &pair.a), (&preview.b, &pair.b)] {
                for plane in 0..left.planes() {
                    for row in 0..left.plane_height(plane) as usize {
                        let width = left.plane_width(plane) as usize;
                        assert_eq!(
                            &left.data(plane)
                                [row * left.stride(plane)..row * left.stride(plane) + width],
                            &right.data(plane)
                                [row * right.stride(plane)..row * right.stride(plane) + width]
                        );
                    }
                }
            }
            count += 1;
        }
        assert_eq!(count, 60);
        actual.prefetch_next(cancel()).unwrap();
        assert!(actual.next_pair(cancel()).unwrap().is_none());
        actual.prefetch_next(cancel()).unwrap();
        assert!(actual.next_pair(cancel()).unwrap().is_none());
        let sought = actual
            .frame_at(Duration::from_millis(400), cancel())
            .unwrap();
        let next = actual.next_pair(cancel()).unwrap().unwrap();
        assert!(next.a_pts > sought.a_pts);
        let mut reference = PairedReader::open_at_pair(&sequence, sought.identity()).unwrap();
        reference.next_pair(&cancel()).unwrap().unwrap();
        assert_eq!(
            next.identity(),
            reference.next_pair(&cancel()).unwrap().unwrap().identity()
        );
    }
}

#[test]
fn prefetched_pairs_do_not_change_retained_originals_or_escape_seek_and_cancellation() {
    use std::sync::atomic::Ordering;
    let dir = tempfile::tempdir().unwrap();
    let path = original(dir.path(), "lookahead", true, false);
    let sequence = RecordingSequence::single(InputSet::new(vec![path]).unwrap()).unwrap();
    let mut preview = PairedPreviewReader::new(&sequence, PreviewAcceleration::Software).unwrap();
    let retained = preview.frame_at(Duration::ZERO, cancel()).unwrap();
    let identity = retained.identity();
    let original = [retained.a.data(0).to_vec(), retained.b.data(0).to_vec()];
    preview.prefetch_next(cancel()).unwrap();
    let sought = preview
        .frame_at(Duration::from_millis(400), cancel())
        .unwrap();
    let mut reference = PairedReader::open(&sequence, Duration::from_millis(400)).unwrap();
    assert_eq!(
        sought.identity(),
        reference.next_pair(&cancel()).unwrap().unwrap().identity()
    );
    preview.prefetch_next(cancel()).unwrap();
    assert_eq!(
        preview.next_pair(cancel()).unwrap().unwrap().identity(),
        reference.next_pair(&cancel()).unwrap().unwrap().identity()
    );

    let cancelled = cancel();
    preview.prefetch_next(cancelled.clone()).unwrap();
    cancelled.store(true, Ordering::Relaxed);
    assert!(matches!(
        preview.next_pair(cancelled),
        Err(insta360_rs::Error::Cancelled)
    ));
    assert_eq!(
        preview
            .frame_at(Duration::ZERO, cancel())
            .unwrap()
            .identity(),
        identity
    );
    let cancelled = cancel();
    preview.prefetch_next(cancelled.clone()).unwrap();
    cancelled.store(true, Ordering::Relaxed);
    // A fresh seek drains cancelled replies without consuming them as its result.
    assert_eq!(
        preview
            .frame_at(Duration::ZERO, cancel())
            .unwrap()
            .identity(),
        identity
    );

    for time in [
        sequence.duration,
        sequence.duration + Duration::from_secs(1),
    ] {
        preview.prefetch_next(cancel()).unwrap();
        assert!(preview.seek_pair(time, cancel()).unwrap().is_none());
        assert!(preview.next_pair(cancel()).unwrap().is_none());
        assert_eq!(
            preview
                .frame_at(Duration::ZERO, cancel())
                .unwrap()
                .identity(),
            identity
        );
    }
    assert_eq!(retained.identity(), identity);
    assert_eq!(
        [retained.a.data(0).to_vec(), retained.b.data(0).to_vec()],
        original,
        "lookahead must not overwrite pixels retained for Save"
    );
    preview.prefetch_next(cancel()).unwrap();
    let (done, completion) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        drop(preview);
        done.send(()).unwrap();
    });
    completion
        .recv_timeout(Duration::from_secs(3))
        .expect("dropping one in-flight pair joins workers");
}

#[test]
fn prefetched_mismatched_lenses_are_drained_before_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let path = original(dir.path(), "lookahead-missing", true, true);
    let sequence = RecordingSequence::single(InputSet::new(vec![path]).unwrap()).unwrap();
    for open in [PairedPreviewReader::new, PairedPreviewReader::for_playback] {
        let mut preview = open(&sequence, PreviewAcceleration::Software).unwrap();
        preview
            .frame_at(Duration::from_millis(100), cancel())
            .unwrap();
        preview.prefetch_next(cancel()).unwrap();
        assert_eq!(
            preview
                .next_pair(cancel())
                .unwrap()
                .unwrap()
                .timestamp_micros,
            133_333
        );
        preview.prefetch_next(cancel()).unwrap();
        let error = preview
            .next_pair(cancel())
            .err()
            .expect("missing partner fails");
        assert!(error.to_string().contains("not simultaneous"), "{error}");
        assert_eq!(
            preview
                .frame_at(Duration::from_millis(200), cancel())
                .unwrap()
                .timestamp_micros,
            200_000
        );
        preview.prefetch_next(cancel()).unwrap();
        assert_eq!(
            preview
                .next_pair(cancel())
                .unwrap()
                .unwrap()
                .timestamp_micros,
            233_333
        );
    }
}

#[test]
fn inspected_inputs_reject_replacements_with_matching_timestamps_and_size() {
    let dir = tempfile::tempdir().unwrap();
    let path = original(dir.path(), "identity", false, false);
    let inputs = InputSet::new(vec![path.clone()]).unwrap();
    let sequence = RecordingSequence::single(inputs.clone()).unwrap();
    let mut preview = PairedPreviewReader::new(&sequence, PreviewAcceleration::Software).unwrap();
    let streams = insta360_rs::MediaSource::open(inputs.clone()).unwrap();
    assert_eq!(inputs, sequence.chapters[0].inputs);
    assert!(sequence.chapters[0].inputs.open_file(1).is_err());
    let original_time = path.metadata().unwrap().modified().unwrap();
    let saved = dir.path().join("saved.insv");
    std::fs::rename(&path, &saved).unwrap();
    std::fs::copy(&saved, &path).unwrap();
    OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(original_time)
        .unwrap();
    assert_eq!(path.metadata().unwrap().modified().unwrap(), original_time);

    let range = PairedReader::open_range(&sequence, Duration::ZERO, Duration::from_millis(300));
    let error = range.err().expect("a new file requires new inspection");
    assert!(error.to_string().contains("input changed"), "{error}");
    let error = preview
        .frame_at(Duration::ZERO, cancel())
        .err()
        .expect("preview must check the same source");
    assert!(error.to_string().contains("input changed"), "{error}");
    let error = streams
        .video_streams()
        .next()
        .unwrap()
        .open_packets()
        .expect_err("replaced packet source");
    assert!(error.to_string().contains("input changed"), "{error}");
    let output = dir.path().join("archive");
    let error = insta360_rs::extraction::extract_sequence(&sequence, &output, &cancel(), |_| {})
        .unwrap_err();
    assert!(error.to_string().contains("input changed"), "{error}");
    let fresh = RecordingSequence::single(inputs).unwrap();
    assert!(PairedReader::open(&fresh, Duration::ZERO).is_ok());
}

#[test]
fn exact_pair_reopening_rejects_invalid_native_identities() {
    let dir = tempfile::tempdir().unwrap();
    let path = original(dir.path(), "identity", false, false);
    let sequence = RecordingSequence::single(InputSet::new(vec![path]).unwrap()).unwrap();
    let mut preview = PairedPreviewReader::new(&sequence, PreviewAcceleration::Software).unwrap();
    let mut pair = preview.frame_at(Duration::ZERO, cancel()).unwrap();
    let identity = pair.identity();
    let mut invalid = identity;
    invalid.chapter_index = sequence.chapters.len();
    assert!(PairedReader::open_at_pair(&sequence, invalid).is_err());
    for time_base in [(0, 1), (1, 0), (-1, 1), (1, -1)] {
        invalid = identity;
        invalid.a_time_base = time_base.into();
        assert!(PairedReader::open_at_pair(&sequence, invalid).is_err());
        pair.a_time_base = invalid.a_time_base;
        assert!(preview.seek_exact_pair(&pair, cancel()).is_err());
    }
    pair.a_time_base = identity.a_time_base;
    for pts in [i64::MIN, identity.a_pts + 1] {
        pair.a_pts = pts;
        pair.b_pts = pts;
        assert!(preview.seek_exact_pair(&pair, cancel()).is_err());
    }
    pair.a_pts = identity.a_pts;
    pair.b_pts = identity.b_pts;
    assert!(matches!(
        preview.seek_exact_pair(&pair, Arc::new(AtomicBool::new(true))),
        Err(insta360_rs::Error::Cancelled)
    ));
    assert_eq!(
        preview.seek_exact_pair(&pair, cancel()).unwrap().identity(),
        identity
    );
    invalid = identity;
    invalid.b_pts += 1;
    assert!(PairedReader::open_at_pair(&sequence, invalid).is_err());
    for pts in [identity.a_pts + 1, 1_000_000] {
        invalid = identity;
        invalid.a_pts = pts;
        invalid.b_pts = pts;
        assert!(PairedReader::open_at_pair(&sequence, invalid)
            .unwrap()
            .next_pair(&cancel())
            .is_err());
    }
}

#[test]
fn missing_partner_is_rejected_and_both_worker_replies_are_drained() {
    let dir = tempfile::tempdir().unwrap();
    let path = original(dir.path(), "missing", true, true);
    let sequence = RecordingSequence::single(InputSet::new(vec![path]).unwrap()).unwrap();
    let mut preview = PairedPreviewReader::new(&sequence, PreviewAcceleration::Software).unwrap();
    let error = preview
        .frame_at(Duration::from_micros(166_666), cancel())
        .err()
        .expect("missing fifth partner must fail");
    assert!(error.to_string().contains("not simultaneous"), "{error}");
    let pair = preview
        .frame_at(Duration::from_millis(200), cancel())
        .unwrap();
    assert_eq!(pair.timestamp_micros, 200_000);
    assert!(matches!(
        preview.frame_at(Duration::ZERO, Arc::new(AtomicBool::new(true))),
        Err(insta360_rs::Error::Cancelled)
    ));
    assert_eq!(
        preview
            .frame_at(Duration::ZERO, cancel())
            .unwrap()
            .timestamp_micros,
        0
    );
    assert!(preview.frame_at(sequence.duration, cancel()).is_err());
    assert!(preview
        .seek_pair(sequence.duration, cancel())
        .unwrap()
        .is_none());
    assert!(preview.next_pair(cancel()).unwrap().is_none());
    assert!(preview
        .seek_pair(sequence.duration + Duration::from_secs(1), cancel())
        .unwrap()
        .is_none());
    assert_eq!(
        preview
            .frame_at(Duration::ZERO, cancel())
            .unwrap()
            .timestamp_micros,
        0
    );
}

#[test]
fn final_seek_does_not_require_an_unrelated_earlier_pair() {
    let dir = tempfile::tempdir().unwrap();
    for (duration, last) in [("0.22", 200_000), ("1", 966_667)] {
        let path = original_with_pattern(dir.path(), duration, true, true, "0", false, duration);
        let sequence = RecordingSequence::single(InputSet::new(vec![path]).unwrap()).unwrap();
        let mut preview =
            PairedPreviewReader::new(&sequence, PreviewAcceleration::Software).unwrap();
        let expected = preview
            .frame_at(Duration::from_micros(last - 1), cancel())
            .unwrap();
        assert_eq!(expected.timestamp_micros, last as i64);
        let missing = Duration::from_micros(166_666);
        let error = preview
            .seek_pair_or_last(missing, cancel())
            .err()
            .expect("missing partner");
        assert!(error.to_string().contains("not simultaneous"), "{error}");
        for time in [Duration::from_micros(last + 1), sequence.duration] {
            let actual = preview.seek_pair_or_last(time, cancel()).unwrap();
            assert_eq!(actual.identity(), expected.identity());
            assert!(preview.next_pair(cancel()).unwrap().is_none());
        }
    }
}

#[test]
fn final_seek_does_not_reopen_an_unrelated_earlier_chapter() {
    let dir = tempfile::tempdir().unwrap();
    let first = original(dir.path(), "first", true, false);
    let mut sequence =
        RecordingSequence::single(InputSet::new(vec![first.clone()]).unwrap()).unwrap();
    let second = original_with_pattern(dir.path(), "short", false, false, "0", false, "0.3");
    let mut next = RecordingSequence::single(InputSet::new(vec![second]).unwrap())
        .unwrap()
        .chapters
        .remove(0);
    next.timeline_start = sequence.duration;
    sequence.duration += next.duration;
    sequence.chapters.push(next);
    let mut preview = PairedPreviewReader::new(&sequence, PreviewAcceleration::Software).unwrap();
    let expected = PairedReader::open(&sequence, Duration::from_millis(1265))
        .unwrap()
        .next_pair(&cancel())
        .unwrap()
        .unwrap();
    std::fs::remove_file(first).unwrap();
    for time in [sequence.duration, Duration::MAX] {
        let actual = preview.seek_pair_or_last(time, cancel()).unwrap();
        assert_eq!(actual.identity(), expected.identity());
        assert_eq!(actual.a.data(0), expected.a.data(0));
        assert_eq!(actual.b.data(0), expected.b.data(0));
        assert!(preview.next_pair(cancel()).unwrap().is_none());
    }
    assert!(preview.seek_pair_or_last(Duration::ZERO, cancel()).is_err());
}

fn repeated_next_selection(
    reader: &mut PairedPreviewReader,
    selection: PreviewSelection,
) -> Option<insta360_rs::FramePair> {
    let mut pair = reader.next_pair(cancel()).unwrap()?;
    for _ in 1..selection.advance.get() {
        let Some(next) = reader.next_pair(cancel()).unwrap() else {
            break;
        };
        pair = next;
    }
    while selection
        .not_before
        .is_some_and(|time| Duration::from_micros(pair.timestamp_micros.max(0) as u64) < time)
    {
        let Some(next) = reader.next_pair(cancel()).unwrap() else {
            break;
        };
        pair = next;
    }
    Some(pair)
}

#[test]
fn selected_native_pairs_match_repeated_decoding_across_gaps_chapters_and_eof() {
    for b_frames in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let first = original_with_pattern(
            dir.path(),
            "selection-gap",
            b_frames,
            false,
            "0.067",
            true,
            "1",
        );
        let second = original(dir.path(), "selection-next", b_frames, false);
        let mut sequence = RecordingSequence::single(InputSet::new(vec![first]).unwrap()).unwrap();
        let mut chapter = RecordingSequence::single(InputSet::new(vec![second]).unwrap())
            .unwrap()
            .chapters
            .remove(0);
        chapter.timeline_start = sequence.duration;
        chapter.inspection.metadata.reverse_video_track_order = Some(true);
        sequence.duration += chapter.duration;
        sequence.chapters.push(chapter);
        for policy in [PreviewAcceleration::Software, PreviewAcceleration::Auto] {
            let mut actual = PairedPreviewReader::new(&sequence, policy).unwrap();
            let mut reference = PairedPreviewReader::new(&sequence, policy).unwrap();
            for (advance, nanoseconds) in [
                (1, None),
                (3, Some(300_000_001)),
                (2, Some(1_100_000_001)),
                (1, None),
                (100, Some(10_000_000_000)),
                (1, None),
            ] {
                let selection = PreviewSelection {
                    advance: std::num::NonZeroU32::new(advance).unwrap(),
                    not_before: nanoseconds.map(Duration::from_nanos),
                };
                actual.prefetch_next(cancel()).unwrap();
                actual.prefetch_next(cancel()).unwrap();
                let expected = repeated_next_selection(&mut reference, selection);
                let selected = actual.next_selected_pair(selection, cancel()).unwrap();
                assert_eq!(selected.is_some(), expected.is_some());
                if let (Some(selected), Some(expected)) = (selected, expected) {
                    assert_same_selected_pair(&selected, &expected);
                }
            }
            let stats = actual.decode_stats();
            assert_eq!(
                stats.validated_pairs,
                reference.decode_stats().materialized_pairs
            );
            assert_eq!(stats.materialized_pairs, 5);
            assert!(stats.validated_pairs > stats.materialized_pairs);
            assert!(
                stats.hardware_transfer_attempts
                    <= 2 * (stats.materialized_pairs + stats.speculative_pairs)
            );
            // Cancellation and a recovery seek must discard any old selected/prefetched state.
            actual.seek_pair(Duration::ZERO, cancel()).unwrap();
            let cancelled = cancel();
            actual.prefetch_next(cancelled.clone()).unwrap();
            cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
            assert!(matches!(
                actual.next_selected_pair(PreviewSelection::default(), cancelled),
                Err(insta360_rs::Error::Cancelled)
            ));
            let first = actual.seek_pair(Duration::ZERO, cancel()).unwrap().unwrap();
            assert_same_selected_pair(
                &first,
                &reference
                    .seek_pair(Duration::ZERO, cancel())
                    .unwrap()
                    .unwrap(),
            );
        }
    }
}

#[test]
fn bounded_selection_preserves_pair_identity_through_a_clock_backlog_and_eof() {
    let dir = tempfile::tempdir().unwrap();
    // A real B-frame clip containing pictures 0..=4 and 16..=29 at 30 fps.
    let path = original_with_pattern(dir.path(), "bounded-gap", true, false, "0", true, "1");
    let sequence = RecordingSequence::single(InputSet::new(vec![path]).unwrap()).unwrap();
    let mut reference = PairedReader::open(&sequence, Duration::ZERO).unwrap();
    let mut reader = PairedPreviewReader::new(&sequence, PreviewAcceleration::Software).unwrap();

    for (cadence, limit, clock_ms, expected_pairs) in [
        (1, 1, Some(2000), 1), // Late clock, one-pair budget.
        (9, 4, None, 4),       // Cadence alone exceeds the budget.
        (1, 4, Some(500), 1),  // Picture 16 crosses the gap and satisfies the clock.
        (2, 4, Some(610), 3),  // Picture 19 satisfies both cadence and clock.
        (2, 4, Some(2000), 4), // Both criteria share one budget.
        (1, 9, Some(2000), 6), // EOF before the budget, retain picture 29.
    ] {
        let selection = PreviewSelection {
            advance: NonZeroU32::new(cadence).unwrap(),
            not_before: clock_ms.map(Duration::from_millis),
        };
        let before = reader.decode_stats();
        reader.prefetch_next(cancel()).unwrap();
        let pair = reader
            .next_selected_pair_bounded(selection, NonZeroU32::new(limit).unwrap(), cancel())
            .unwrap()
            .unwrap();
        let after = reader.decode_stats();
        assert_eq!(
            after.validated_pairs - before.validated_pairs,
            expected_pairs
        );
        assert_eq!(after.materialized_pairs - before.materialized_pairs, 1);
        let mut expected = reference.next_pair(&cancel()).unwrap().unwrap();
        for _ in 1..expected_pairs {
            expected = reference.next_pair(&cancel()).unwrap().unwrap();
        }
        assert_same_selected_pair(&pair, &expected);
    }
    assert!(reference.next_pair(&cancel()).unwrap().is_none());
    assert!(reader
        .next_selected_pair_bounded(PreviewSelection::default(), NonZeroU32::MIN, cancel())
        .unwrap()
        .is_none());
}

#[test]
fn selection_validates_missing_partners_even_when_their_frames_would_be_discarded() {
    let dir = tempfile::tempdir().unwrap();
    let path = original(dir.path(), "selection-missing", true, true);
    let sequence = RecordingSequence::single(InputSet::new(vec![path]).unwrap()).unwrap();
    for policy in [PreviewAcceleration::Software, PreviewAcceleration::Auto] {
        let mut reader = PairedPreviewReader::new(&sequence, policy).unwrap();
        let error = reader
            .next_selected_pair(
                PreviewSelection {
                    advance: std::num::NonZeroU32::new(12).unwrap(),
                    not_before: Some(Duration::from_millis(500)),
                },
                cancel(),
            )
            .err()
            .expect("discarded unmatched pair must still fail");
        assert!(error.to_string().contains("not simultaneous"), "{error}");
        assert_eq!(reader.decode_stats().materialized_pairs, 0);
        assert_eq!(reader.decode_stats().hardware_transfer_attempts, 0);
        assert_eq!(
            reader
                .seek_pair(Duration::from_millis(200), cancel())
                .unwrap()
                .unwrap()
                .timestamp_micros,
            200_000
        );
    }
}
