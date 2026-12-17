use std::fs;
use std::time::Duration;

use insta360_rs::container::FileSplitType;
use insta360_rs::{probe, InputSet, InsvReader, RecordingSequence};

fn varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 128 {
        out.push((value as u8) | 128);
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
fn bmff(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
    out.extend(kind);
    out.extend(payload);
    out
}
fn metadata(index: u32, total: u32, split: u32, identity: &str) -> Vec<u8> {
    metadata_for_capture(index, total, split, identity, 20)
}
fn metadata_for_capture(
    index: u32,
    total: u32,
    split: u32,
    identity: &str,
    capture_type: u32,
) -> Vec<u8> {
    let mut data = group_metadata(index, total, split, identity, capture_type);
    integer(&mut data, 80, 2);
    integer(&mut data, 131, 3);
    data
}
fn group_metadata(
    index: u32,
    total: u32,
    split: u32,
    identity: &str,
    capture_type: u32,
) -> Vec<u8> {
    let mut data = Vec::new();
    bytes(&mut data, 1, b"SERIAL-1");
    bytes(&mut data, 2, b"Insta360 X5");
    let mut group = Vec::new();
    integer(&mut group, 1, capture_type.into());
    integer(&mut group, 2, index.into());
    bytes(&mut group, 3, identity.as_bytes());
    integer(&mut group, 4, total.into());
    bytes(&mut data, 26, &group);
    integer(&mut data, 88, split.into());
    data
}
fn trailer(data: &[u8]) -> Vec<u8> {
    let mut payload = data.to_vec();
    payload.extend([1, 1]);
    payload.extend((data.len() as u32).to_le_bytes());
    let mut index = vec![0u8; 20];
    index[10] = 1;
    index[11] = 1;
    index[12..16].copy_from_slice(&(data.len() as u32).to_le_bytes());
    payload.extend(&index);
    payload.extend([0, 0]);
    payload.extend((index.len() as u32).to_le_bytes());
    payload.extend([0u8; 32]);
    payload.extend(((payload.len() + 40) as u32).to_le_bytes());
    payload.extend(3u32.to_le_bytes());
    payload.extend(b"8db42d694ccc418790edff439fe026bf");
    bmff(b"inst", &payload)
}
fn track() -> Vec<u8> {
    let mut mdhd = vec![0u8; 12];
    mdhd.extend(30u32.to_be_bytes());
    mdhd.extend(30u32.to_be_bytes());
    mdhd.extend([0u8; 4]);
    let mut hdlr = vec![0u8; 8];
    hdlr.extend(b"vide");
    hdlr.extend([0u8; 12]);
    let mut sample = vec![0u8; 36];
    sample[0..4].copy_from_slice(&36u32.to_be_bytes());
    sample[4..8].copy_from_slice(b"mp4v");
    sample[32..34].copy_from_slice(&64u16.to_be_bytes());
    sample[34..36].copy_from_slice(&64u16.to_be_bytes());
    let mut stsd = vec![0u8; 4];
    stsd.extend(1u32.to_be_bytes());
    stsd.extend(sample);
    let mut stts = vec![0u8; 4];
    stts.extend(1u32.to_be_bytes());
    stts.extend(30u32.to_be_bytes());
    stts.extend(1u32.to_be_bytes());
    let mut stbl = bmff(b"stsd", &stsd);
    stbl.extend(bmff(b"stts", &stts));
    let mut mdia = bmff(b"mdhd", &mdhd);
    mdia.extend(bmff(b"hdlr", &hdlr));
    mdia.extend(bmff(b"minf", &bmff(b"stbl", &stbl)));
    bmff(b"trak", &bmff(b"mdia", &mdia))
}
fn fixture(data: &[u8]) -> Vec<u8> {
    let mut out = bmff(b"ftyp", b"isom\0\0\0\0isom");
    let mut tracks = track();
    tracks.extend(track());
    out.extend(bmff(b"moov", &tracks));
    out.extend(trailer(data));
    out
}
fn write(
    dir: &std::path::Path,
    index: u32,
    total: u32,
    split: u32,
    identity: &str,
) -> std::path::PathBuf {
    let path = dir.join(format!("VID_20260101_120000_00_{index:03}.insv"));
    fs::write(&path, fixture(&metadata(index, total, split, identity))).unwrap();
    path
}
const OFFSET: &[u8] = b"2_30_32_32_0_0_0_30_96_32_0_0_180_128_64_1025";

fn split_eye(index: u32, stamp: Option<u64>, offset: Option<&[u8]>) -> Vec<u8> {
    let mut data = group_metadata(index, 0, 2, "lens-group", 20);
    integer(&mut data, 79, 1);
    integer(&mut data, 131, 2);
    integer(&mut data, 62, 1);
    if let Some(stamp) = stamp {
        integer(&mut data, 24, stamp);
    }
    if let Some(value) = offset {
        bytes(&mut data, 5, value);
    }
    data
}

fn write_eye(path: &std::path::Path, metadata: &[u8], codec: &[u8; 4]) {
    let mut video = track();
    let sample = video.windows(4).position(|value| value == b"mp4v").unwrap();
    video[sample..sample + 4].copy_from_slice(codec);
    let mut file = bmff(b"ftyp", b"isom\0\0\0\0isom");
    file.extend(bmff(b"moov", &video));
    file.extend(trailer(metadata));
    fs::write(path, file).unwrap();
}

#[test]
fn explicitly_selected_renamed_pairs_require_identity_and_one_offset_owner() {
    let dir = tempfile::tempdir().unwrap();
    let primary = dir.path().join("front.insv");
    let secondary = dir.path().join("back.insv");
    let original = split_eye(0, Some(123), Some(OFFSET));
    let companion = split_eye(0, Some(123), None);
    write_eye(&primary, &original, b"mp4v");
    write_eye(&secondary, &companion, b"mp4v");
    let reversed = vec![secondary.clone(), primary.clone()];
    let inputs = InputSet::new(reversed.clone()).unwrap();
    assert_eq!(inputs.paths(), &[primary.clone(), secondary.clone()]);
    assert_eq!(
        InputSet::selected_pairs(&reversed).unwrap(),
        std::slice::from_ref(&inputs)
    );
    assert_eq!(
        RecordingSequence::single(inputs.clone())
            .unwrap()
            .chapters
            .len(),
        1
    );
    assert_eq!(probe(&inputs).unwrap().video_tracks.len(), 2);
    let mut wrong_layout = group_metadata(0, 0, 2, "lens-group", 20);
    integer(&mut wrong_layout, 79, 2);
    for (data, codec) in [
        (split_eye(1, Some(123), None), b"mp4v"),
        (split_eye(0, Some(124), None), b"mp4v"),
        (original, b"mp4v"),
        (wrong_layout, b"mp4v"),
        (companion.clone(), b"hvc1"),
    ] {
        write_eye(&secondary, &data, codec);
        assert!(InputSet::new(reversed.clone()).is_err());
        assert!(RecordingSequence::single(inputs.clone()).is_err());
        assert!(probe(&inputs).is_err());
    }
    write_eye(&secondary, &companion, b"mp4v");
    write_eye(&primary, &split_eye(0, Some(123), Some(b"2_")), b"mp4v");
    assert!(InputSet::new(reversed).is_err());
    assert!(RecordingSequence::single(inputs.clone()).is_err());
    assert!(probe(&inputs).is_err());
}

#[test]
fn paired_names_cannot_hide_conflicting_clocks_codecs_or_group_declarations() {
    let dir = tempfile::tempdir().unwrap();
    let primary = dir.path().join("VID_00_001.insv");
    let secondary = dir.path().join("VID_10_001.insv");
    write_eye(
        &primary,
        &split_eye(0, Some(2_000_000), Some(OFFSET)),
        b"mp4v",
    );
    for (clock, codec) in [(Some(62_000_000), b"mp4v"), (Some(2_000_000), b"hvc1")] {
        write_eye(&secondary, &split_eye(0, clock, None), codec);
        for path in [&primary, &secondary] {
            assert!(RecordingSequence::discover(path).is_err());
        }
        let inputs = InputSet::new(vec![secondary.clone(), primary.clone()]).unwrap();
        assert!(probe(&inputs).is_err());
        assert!(RecordingSequence::new(vec![inputs.clone()]).is_err());
        // Raw recovery must retain the original independent sensor clocks.
        assert!(RecordingSequence::single(inputs).is_ok());
    }
    write_eye(&secondary, &split_eye(0, None, None), b"mp4v");
    assert!(RecordingSequence::discover(&primary).is_ok());
    let mut malformed = Vec::new();
    bytes(&mut malformed, 26, &[0x12, 1, 0]);
    write_eye(&primary, &[], b"mp4v");
    write_eye(&secondary, &malformed, b"mp4v");
    assert!(RecordingSequence::discover(&primary).is_err());
}

#[test]
fn mixed_selection_claims_each_eye_before_looking_for_neighbors() {
    let dir = tempfile::tempdir().unwrap();
    let paths = [
        "VID_00_001.insv",
        "VID_10_001.insv",
        "a.insv",
        "b.insv",
        "VID_00_003.insv",
        "d.insv",
    ]
    .map(|name| dir.path().join(name));
    for (i, path) in paths.iter().enumerate() {
        let group_index = (i / 2 * 2) as u32;
        write_eye(
            path,
            &split_eye(
                group_index,
                Some(u64::from(group_index) + 1),
                (i % 2 == 0).then_some(OFFSET),
            ),
            b"mp4v",
        );
    }
    // The two last chapters have either one or both markers missing. Never
    // pair their files just because they happen to be in the same directory.
    assert_eq!(
        RecordingSequence::discover(&paths[1])
            .unwrap()
            .chapters
            .len(),
        1
    );
    assert!(RecordingSequence::discover(&paths[4]).is_err());
    for order in [
        vec![1, 0, 3, 2, 4, 5],
        vec![5, 4, 2, 3, 3, 0],
        vec![3, 2, 4, 5],
    ] {
        let selected = order.iter().map(|&i| paths[i].clone()).collect::<Vec<_>>();
        let result = RecordingSequence::from_selection(&selected, true).unwrap();
        assert_eq!(result.len(), 1);
        let (anchor, recording) = &result[0];
        assert_eq!(anchor, &selected[0].canonicalize().unwrap());
        assert_eq!(recording.chapters.len(), 3);
        assert_eq!(
            recording.paths().cloned().collect::<Vec<_>>(),
            paths.each_ref().map(|p| p.canonicalize().unwrap())
        );
    }
    let separate = RecordingSequence::from_selection(&paths, false).unwrap();
    assert_eq!(separate.len(), 3);
    assert!(separate
        .iter()
        .all(|(_, seq)| seq.complete && seq.chapters.len() == 1));
    let duplicate = dir.path().join("other.insv");
    fs::copy(&paths[3], &duplicate).unwrap();
    assert!(RecordingSequence::from_selection(
        &[paths[2].clone(), paths[3].clone(), duplicate],
        true
    )
    .is_err());
}

#[test]
fn per_eye_opaque_profiles_do_not_veto_named_archives() {
    let dir = tempfile::tempdir().unwrap();
    let primary = dir.path().join("VID_00_001.insv");
    let secondary = dir.path().join("VID_10_001.insv");
    let data = split_eye(0, None, Some(OFFSET));
    let mut ab = data.clone();
    let mut ba = data.clone();
    bytes(&mut ab, 145, &[10, 0, 66, 1, 7]);
    bytes(&mut ba, 145, &[66, 1, 7, 10, 0]);
    for (a, b) in [(&data, &ab), (&ba, &data), (&ab, &ba)] {
        write_eye(&primary, a, b"mp4v");
        write_eye(&secondary, b, b"mp4v");
        let sequence = RecordingSequence::discover(&primary).unwrap();
        assert_eq!(sequence.paths().count(), 2);
        assert_eq!(
            sequence.chapters[0].inspection.metadata.profile_extensions,
            insta360_rs::container::decode_metadata_record(a)
                .unwrap()
                .profile_extensions
        );
    }

    // A distinct measured offset affects calibration, unlike opaque profiles.
    let mut other_offset = OFFSET.to_vec();
    other_offset[3] = b'1';
    write_eye(
        &secondary,
        &split_eye(0, None, Some(&other_offset)),
        b"mp4v",
    );
    let sequence = RecordingSequence::discover(&primary).unwrap();
    assert_eq!(sequence.paths().count(), 2);
    let error = insta360_rs::CalibrationResolver::default()
        .resolve_metadata(
            &sequence.chapters[0].inspection.metadata,
            &insta360_rs::OpticalConfig::default(),
            insta360_rs::calibration::OffsetSource::Current,
        )
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("conflicting calibration offsets"));
}

#[test]
fn chapter_audio_count_includes_the_secondary_input_without_changing_primary_inspection() {
    let directory = tempfile::tempdir().unwrap();
    let primary = directory.path().join("VID_20260101_120000_00_001.insv");
    let secondary = directory.path().join("VID_20260101_120000_10_001.insv");
    let data = metadata(0, 1, 1, "audio-pair");
    fs::write(&primary, fixture(&data)).unwrap();
    let mut handler = vec![0; 8];
    handler.extend(b"soun");
    let mut tracks = track();
    tracks.extend(track());
    tracks.extend(bmff(b"trak", &bmff(b"mdia", &bmff(b"hdlr", &handler))));
    let mut second = bmff(b"ftyp", b"isom\0\0\0\0isom");
    second.extend(bmff(b"moov", &tracks));
    second.extend(trailer(&data));
    fs::write(&secondary, second).unwrap();
    let sequence = RecordingSequence::single(InputSet::discover(&primary).unwrap()).unwrap();
    assert_eq!(sequence.chapters[0].inputs.paths().len(), 2);
    assert_eq!(sequence.chapters[0].inspection.audio_track_count, 0);
    assert_eq!(sequence.chapters[0].audio_track_count, 1);
}

#[test]
fn chapter_color_compatibility_uses_both_lens_files() {
    let directory = tempfile::tempdir().unwrap();
    let pair = |index: u32, modes: [Option<u8>; 2]| {
        let mut paths = Vec::new();
        for (lens, mode) in ["00", "10"].into_iter().zip(modes) {
            let path = directory
                .path()
                .join(format!("VID_20260101_120000_{lens}_{index:03}.insv"));
            let mut data = metadata(index, 2, 2, "color-pair");
            if let Some(mode) = mode {
                bytes(&mut data, 212, &[64, mode]);
            }
            fs::write(&path, fixture(&data)).unwrap();
            paths.push(path);
        }
        InputSet::new(paths).unwrap()
    };
    let first = pair(0, [None, Some(1)]);
    let second = pair(1, [Some(1), None]);
    RecordingSequence::new(vec![first.clone(), second]).unwrap();
    for other in [[None, Some(2)], [Some(1), Some(2)]] {
        assert!(RecordingSequence::new(vec![first.clone(), pair(1, other)]).is_err());
    }
}

#[test]
fn decodes_split_group_and_retains_original_fields() {
    let data = fixture(&metadata(1, 3, 2, "camera-group"));
    let inspection = InsvReader::new(std::io::Cursor::new(data))
        .unwrap()
        .inspect()
        .unwrap();
    assert_eq!(
        inspection.metadata.file_split_type,
        Some(FileSplitType::Split)
    );
    let group = inspection.metadata.recording_group.unwrap();
    assert_eq!((group.index, group.total, group.capture_type), (1, 3, 20));
    assert_eq!(group.identity, "camera-group");
    assert!(inspection
        .metadata
        .unknown_fields
        .iter()
        .any(|field| field.number == 26));
    assert!(inspection
        .metadata
        .unknown_fields
        .iter()
        .any(|field| field.number == 88));
}
#[test]
fn conflicting_or_malformed_group_is_never_used_for_discovery() {
    let mut data = metadata(0, 2, 2, "first");
    let mut other = Vec::new();
    bytes(&mut other, 3, b"second");
    bytes(&mut data, 26, &other);
    let inspection = InsvReader::new(std::io::Cursor::new(fixture(&data)))
        .unwrap()
        .inspect()
        .unwrap();
    assert!(inspection.metadata.sequence_metadata_invalid);
    assert!(inspection.metadata.recording_group.is_none());
    let mut data = metadata(0, 2, 2, "first");
    integer(&mut data, 88, u64::MAX);
    assert!(
        InsvReader::new(std::io::Cursor::new(fixture(&data)))
            .unwrap()
            .inspect()
            .unwrap()
            .metadata
            .sequence_metadata_invalid
    );
}
#[test]
fn orders_camera_chapters_and_resolves_half_open_global_timeline() {
    let dir = tempfile::tempdir().unwrap();
    let b = write(dir.path(), 1, 2, 2, "same");
    let a = write(dir.path(), 0, 2, 2, "same");
    let sequence = RecordingSequence::new(vec![
        InputSet::discover(b).unwrap(),
        InputSet::discover(a).unwrap(),
    ])
    .unwrap();
    assert!(!sequence.complete);
    assert!(sequence.warnings.is_empty());
    assert_eq!(sequence.duration, Duration::from_secs(2));
    assert_eq!(sequence.chapters[0].group_index, Some(0));
    assert_eq!(sequence.chapter_at(Duration::from_millis(999)), Some(0));
    assert_eq!(sequence.chapter_at(Duration::from_secs(1)), Some(1));
    assert_eq!(sequence.chapter_at(Duration::from_secs(2)), None);
}
#[test]
fn discovery_does_not_group_nonsplit_identity_and_explicit_single_is_complete() {
    let dir = tempfile::tempdir().unwrap();
    let a = write(dir.path(), 0, 3, 1, "same");
    write(dir.path(), 1, 3, 1, "same");
    let nonsplit = RecordingSequence::discover(&a).unwrap();
    assert_eq!(nonsplit.chapters.len(), 1);
    assert!(nonsplit.complete);
    write(dir.path(), 0, 3, 2, "same");
    write(dir.path(), 2, 3, 2, "same");
    let sequence = RecordingSequence::discover(&a).unwrap();
    assert_eq!(sequence.chapters.len(), 2);
    assert_unverified_coverage(&sequence);
    let single = RecordingSequence::single(InputSet::discover(a).unwrap()).unwrap();
    assert!(single.complete);
    assert!(single.require_complete().is_ok());
}

#[test]
fn discovery_accepts_a_bare_relative_filename() {
    const CHILD: &str = "INSTA360_RS_RELATIVE_DISCOVERY_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let sequence = RecordingSequence::discover("VID_20260101_120000_00_000.insv")
            .expect("discover split chapters from the current directory");
        assert_eq!(sequence.chapters.len(), 2);
        assert_eq!(sequence.duration, Duration::from_secs(2));
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), 0, 0, 2, "relative");
    write(dir.path(), 2, 0, 2, "relative");
    // Isolate cwd in a subprocess: changing it would race other fixture tests.
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "discovery_accepts_a_bare_relative_filename",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn ambiguous_sequence_metadata_cannot_claim_complete_automatic_selection() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), 0, 0, 2, "invalid");
    for malformed in 0..6 {
        let mut data = metadata(0, 0, 2, "invalid");
        match malformed {
            0 => integer(&mut data, 88, 1),
            1 => integer(&mut data, 88, u64::MAX),
            2 => bytes(&mut data, 88, b"wrong wire type"),
            3 => integer(&mut data, 26, 2),
            4 => bytes(&mut data, 26, &[0x1a, 1, 0xff]),
            5 => bytes(&mut data, 26, &[0x12, 1, 0]),
            _ => unreachable!(),
        }
        fs::write(&path, fixture(&data)).unwrap();
        assert!(RecordingSequence::discover(&path).is_err());
        let inputs = InputSet::new(vec![path.clone()]).unwrap();
        assert!(RecordingSequence::new(vec![inputs.clone()]).is_err());
        assert!(RecordingSequence::single(inputs).unwrap().complete);
    }
}

#[test]
fn actual_chapter_and_directory_limits_are_enforced() {
    let dir = tempfile::tempdir().unwrap();
    let mut inputs = Vec::new();
    for index in 0..4096 {
        let path = write(dir.path(), index, 0, 2, "bounded");
        inputs.push(InputSet::new(vec![path]).unwrap());
    }
    let sequence = RecordingSequence::new(inputs.clone()).unwrap();
    assert_eq!(sequence.chapters.len(), 4096);
    assert_eq!(sequence.duration, Duration::from_secs(4096));
    assert_eq!(
        sequence.chapter_at(Duration::from_millis(4_095_999)),
        Some(4095)
    );
    inputs.push(inputs[0].clone());
    assert!(RecordingSequence::new(inputs)
        .unwrap_err()
        .to_string()
        .contains("4096"));
    // Invalid unrelated files still count toward bounded directory inspection.
    for index in 4096..8193 {
        fs::write(dir.path().join(format!("unrelated-{index}.insv")), []).unwrap();
    }
    assert!(
        RecordingSequence::discover(&sequence.chapters[0].inputs.paths()[0])
            .unwrap_err()
            .to_string()
            .contains("too many INSV candidates")
    );
    assert!(RecordingSequence::new(Vec::new()).is_err());
}

fn assert_unverified_coverage(sequence: &RecordingSequence) {
    assert!(!sequence.complete);
    assert!(sequence.warnings.is_empty(), "{:?}", sequence.warnings);
    let error = sequence.require_complete().unwrap_err().to_string();
    assert!(error.contains("completeness is unknown"), "{error}");
    assert!(!error.contains("missing"), "{error}");
}

fn clocked_inspection(index: u32, timestamp_us: u64) -> insta360_rs::container::InsvInspection {
    let mut data = metadata(index, 0, 2, "clocked-group");
    integer(&mut data, 24, timestamp_us);
    integer(&mut data, 62, 1);
    InsvReader::new(std::io::Cursor::new(fixture(&data)))
        .unwrap()
        .inspect()
        .unwrap()
}

#[test]
fn capture_gaps_use_recorded_time_not_filename_or_submedia_stride() {
    let dir = tempfile::tempdir().unwrap();
    let a = write(dir.path(), 3, 0, 2, "clocked-group");
    let b = write(dir.path(), 400, 0, 2, "clocked-group");
    let mut sequence = RecordingSequence::new(vec![
        InputSet::discover(a).unwrap(),
        InputSet::discover(b).unwrap(),
    ])
    .unwrap();
    sequence.chapters[0].inspection = clocked_inspection(3, 37_320_570);
    sequence.chapters[1].inspection = clocked_inspection(400, 38_284_613);
    // A real-camera-sized boundary overlap and wildly sparse indices are valid.
    assert!(!sequence.has_capture_gap());
    sequence.chapters[1]
        .inspection
        .metadata
        .first_frame_timestamp = Some(1_838_284_613);
    assert!(sequence.has_capture_gap());
    sequence.chapters[1].inspection.metadata.is_raw_gyro = None;
    assert!(
        !sequence.has_capture_gap(),
        "unknown clock units must remain unknown"
    );
    sequence.chapters[1].inspection.metadata.is_raw_gyro = Some(true);
    for subtype in [0, 2, 6, 8, 9] {
        for chapter in &mut sequence.chapters {
            chapter
                .inspection
                .metadata
                .recording_group
                .as_mut()
                .unwrap()
                .capture_type = subtype;
        }
        assert_eq!(sequence.has_capture_gap(), matches!(subtype, 0 | 6));
    }
    for chapter in &mut sequence.chapters {
        chapter
            .inspection
            .metadata
            .recording_group
            .as_mut()
            .unwrap()
            .capture_type = 0;
    }
    sequence.chapters[0]
        .inspection
        .metadata
        .unknown_fields
        .push(insta360_rs::container::UnknownMetadataField {
            number: 133,
            value: insta360_rs::container::UnknownMetadataValue::LengthDelimited(Vec::new()),
        });
    assert!(!sequence.has_capture_gap());
    sequence.chapters[0]
        .inspection
        .metadata
        .unknown_fields
        .pop();
    sequence.chapters[0]
        .inspection
        .metadata
        .timelapse_interval_ms = Some(2000);
    assert!(
        !sequence.has_capture_gap(),
        "capture and playback clocks differ for time-lapse"
    );
}

#[test]
fn only_matching_preview_capture_time_can_prove_unavailable_original_footage() {
    let dir = tempfile::tempdir().unwrap();
    let a = write(dir.path(), 3, 0, 2, "clocked-group");
    let b = write(dir.path(), 400, 0, 2, "clocked-group");
    let mut sequence = RecordingSequence::new(vec![
        InputSet::discover(a).unwrap(),
        InputSet::discover(b).unwrap(),
    ])
    .unwrap();
    sequence.chapters[0].inspection = clocked_inspection(3, 10_000_000);
    sequence.chapters[1].inspection = clocked_inspection(400, 11_000_000);
    let mut preview = clocked_inspection(999, 11_000_000);
    assert!(
        !sequence.lacks_preview_footage(&preview),
        "indices do not match one-to-one"
    );
    preview.metadata.first_frame_timestamp = Some(12_000_000);
    preview.duration = Some(Duration::from_secs(157));
    assert!(
        sequence.lacks_preview_footage(&preview),
        "a missing final original starts at the preceding original's end"
    );
    preview.metadata.first_frame_timestamp = Some(1_810_000_000);
    assert!(
        sequence.lacks_preview_footage(&preview),
        "a later preview represents another original"
    );
    preview.metadata.serial = Some("OTHER-CAMERA".into());
    assert!(!sequence.lacks_preview_footage(&preview));
    preview.metadata.serial = Some("SERIAL-1".into());
    preview.metadata.recording_group.as_mut().unwrap().identity = "other-group".into();
    assert!(!sequence.lacks_preview_footage(&preview));
    preview.metadata.recording_group.as_mut().unwrap().identity = "clocked-group".into();
    sequence.chapters[0]
        .inspection
        .metadata
        .first_frame_timestamp = None;
    assert!(
        !sequence.lacks_preview_footage(&preview),
        "unknown original coverage is not absence"
    );
}

#[test]
fn duplicate_unrelated_and_conflicting_members_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let a = write(dir.path(), 0, 0, 2, "same");
    let b = write(dir.path(), 2, 0, 2, "same");
    assert!(RecordingSequence::new(vec![
        InputSet::discover(&a).unwrap(),
        InputSet::discover(&a).unwrap()
    ])
    .unwrap_err()
    .to_string()
    .contains("duplicate"));
    fs::write(&b, fixture(&metadata(2, 2, 2, "different"))).unwrap();
    assert!(RecordingSequence::new(vec![
        InputSet::discover(&a).unwrap(),
        InputSet::discover(&b).unwrap()
    ])
    .unwrap_err()
    .to_string()
    .contains("identity"));
    fs::write(&a, fixture(&metadata(0, 4, 2, "same"))).unwrap();
    fs::write(&b, fixture(&metadata(2, 3, 2, "same"))).unwrap();
    assert!(RecordingSequence::discover(a)
        .unwrap_err()
        .to_string()
        .contains("conflicting recording totals"));
}

#[test]
fn shared_group_identity_does_not_bypass_camera_compatibility() {
    let dir = tempfile::tempdir().unwrap();
    let first = write(dir.path(), 0, 0, 2, "same");
    let second = write(dir.path(), 2, 0, 2, "same");
    let mut data = metadata(2, 0, 2, "same");
    let serial = data
        .windows(8)
        .position(|bytes| bytes == b"SERIAL-1")
        .unwrap();
    data[serial + 7] = b'2';
    fs::write(second, fixture(&data)).unwrap();
    assert!(RecordingSequence::discover(first)
        .unwrap_err()
        .to_string()
        .contains("incompatible camera"));
}

#[test]
fn hdr_originals_with_interleaved_preview_indices_are_available_chapters() {
    for total in [0, 4] {
        let dir = tempfile::tempdir().unwrap();
        let originals = [
            dir.path().join("VID_20260101_120000_00_003.insv"),
            dir.path().join("VID_20260101_120000_00_004.insv"),
        ];
        let proxies = [
            dir.path().join("LRV_20260101_120000_01_003.lrv"),
            dir.path().join("LRV_20260101_120000_01_004.lrv"),
        ];
        for (position, (original, proxy)) in originals.iter().zip(&proxies).enumerate() {
            let index = position as u32 * 2;
            fs::write(
                original,
                fixture(&metadata_for_capture(index, total, 2, "hdr-group", 6)),
            )
            .unwrap();
            fs::write(
                proxy,
                fixture(&metadata_for_capture(index + 1, total, 2, "hdr-group", 6)),
            )
            .unwrap();
        }
        let sequence = RecordingSequence::discover(&originals[1]).unwrap();
        assert_unverified_coverage(&sequence);
        assert_eq!(
            sequence.paths().collect::<Vec<_>>(),
            originals.iter().collect::<Vec<_>>()
        );
        assert_eq!(
            sequence
                .chapters
                .iter()
                .map(|chapter| chapter.group_index)
                .collect::<Vec<_>>(),
            [Some(0), Some(2)]
        );
        assert_eq!(sequence.duration, Duration::from_secs(2));
        assert_eq!(sequence.chapter_at(Duration::from_secs(1)), Some(1));
        // An absent proxy cannot change original chapter selection or duration.
        fs::remove_file(&proxies[0]).unwrap();
        assert_eq!(
            RecordingSequence::discover(&originals[0]).unwrap().duration,
            sequence.duration
        );
    }
}

#[test]
fn member_indices_and_filename_counters_do_not_imply_a_missing_prefix() {
    for origin in [1, 27, 9000, u32::MAX - 1] {
        let dir = tempfile::tempdir().unwrap();
        let first = write(dir.path(), origin, 2, 2, "same");
        let second = write(dir.path(), origin + 1, 2, 2, "same");
        let arbitrary_name = dir.path().join("VID_20260101_120000_00_9876.insv");
        fs::rename(&first, &arbitrary_name).unwrap();
        let sequence = RecordingSequence::discover(second).unwrap();
        assert_unverified_coverage(&sequence);
        assert_eq!(sequence.chapters.len(), 2);
        assert_eq!(sequence.chapters[0].group_index, Some(origin));
        assert_eq!(sequence.chapters[0].inputs.paths(), &[arbitrary_name]);
        assert_eq!(sequence.duration, Duration::from_secs(2));
    }
}

#[test]
fn unknown_totals_allow_one_or_multiple_available_chapters() {
    let dir = tempfile::tempdir().unwrap();
    let first = write(dir.path(), 42, 0, 2, "same");
    for expected_count in [1, 2] {
        if expected_count == 2 {
            write(dir.path(), 44, 0, 2, "same");
        }
        let sequence = RecordingSequence::discover(&first).unwrap();
        assert_eq!(sequence.chapters.len(), expected_count);
        assert_unverified_coverage(&sequence);
    }
}

#[test]
fn submedia_totals_are_not_compared_with_original_chapter_counts() {
    for total in [1, 2, 3, 4, u32::MAX] {
        let dir = tempfile::tempdir().unwrap();
        let first = write(dir.path(), 17, 0, 2, "same");
        write(dir.path(), 19, total, 2, "same");
        let sequence = RecordingSequence::discover(first).unwrap();
        assert_eq!(sequence.chapters.len(), 2);
        assert_unverified_coverage(&sequence);
    }
}

#[test]
fn extreme_indices_and_declared_counts_do_not_allocate_by_metadata_position() {
    let dir = tempfile::tempdir().unwrap();
    for total in [0, u32::MAX] {
        let path = write(dir.path(), u32::MAX, total, 2, "same");
        let sequence = RecordingSequence::discover(path).unwrap();
        assert_eq!(sequence.chapters.len(), 1);
        assert_unverified_coverage(&sequence);
    }
}

#[cfg(feature = "media")]
mod decoded {
    use super::*;
    use insta360_rs::PairedReader;
    use std::sync::atomic::AtomicBool;

    fn video(dir: &std::path::Path, index: u32, total: u32) -> std::path::PathBuf {
        let path = dir.join(format!("VID_20260101_130000_00_{index:03}.insv"));
        let output = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=64x64:rate=30:duration=0.4",
                "-map",
                "0:v",
                "-map",
                "0:v",
                "-c:v",
                "mpeg4",
                "-bf",
                "2",
                "-threads",
                "1",
                "-f",
                "mp4",
            ])
            .arg(&path)
            .output()
            .expect("fixture ffmpeg");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        use std::io::Write;
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(&trailer(&metadata(index, total, 2, "decoded-group")))
            .unwrap();
        path
    }
    #[test]
    fn decodes_matching_pairs_and_drains_delayed_frames_across_chapters() {
        let dir = tempfile::tempdir().unwrap();
        let a = video(dir.path(), 0, 2);
        video(dir.path(), 1, 2);
        let sequence = RecordingSequence::discover(a).unwrap();
        let cancel = AtomicBool::new(false);
        let mut reader = PairedReader::open(&sequence, Duration::ZERO).unwrap();
        let mut times = Vec::new();
        let mut chapters = Vec::new();
        while let Some(pair) = reader.next_pair(&cancel).unwrap() {
            assert_eq!(pair.a.data(0), pair.b.data(0));
            times.push(pair.timestamp_micros);
            chapters.push(pair.chapter_index);
        }
        assert_eq!(times.len(), 24);
        assert!(times.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(&chapters[..12], &[0; 12]);
        assert_eq!(&chapters[12..], &[1; 12]);
        assert_eq!(times[12], 400000);
    }
    #[test]
    fn sampled_range_checks_exact_clocks_across_chapters_without_holding_at_eof() {
        let dir = tempfile::tempdir().unwrap();
        let a = video(dir.path(), 0, 2);
        video(dir.path(), 1, 2);
        let sequence = RecordingSequence::discover(a).unwrap();
        let cancel = AtomicBool::new(false);
        let end = Duration::from_millis(500);
        let mut reader =
            PairedReader::open_accelerated_range(&sequence, Duration::ZERO, end).unwrap();
        assert!(matches!(
            reader.next_pair_at_or_after(Duration::ZERO, &AtomicBool::new(true)),
            Err(insta360_rs::Error::Cancelled)
        ));
        // 2/30 s displays as 66667 us but is strictly earlier.
        for (target, chapter, expected) in [
            (66_667, 0, 100_000),
            (400_000, 1, 400_000),
            (400_000, 1, 433_333),
        ] {
            let time = Duration::from_micros(target);
            let pair = reader
                .next_pair_at_or_after(time, &cancel)
                .unwrap()
                .unwrap();
            assert_eq!(pair.chapter_index, chapter);
            assert_eq!(pair.timestamp_micros, expected);
            assert!(!reader.pair_before_time(&pair, time).unwrap());
            assert_eq!(reader.frame_sources(&pair).unwrap()[1].stream_index, 1);
        }
        assert!(reader
            .next_pair_at_or_after(end, &cancel)
            .unwrap()
            .is_none());
        assert!(reader.next_pair(&cancel).unwrap().is_none());
        let stats = reader.decode_stats();
        assert_eq!(stats.validated_pairs, 15);
        assert_eq!(stats.materialized_pairs, 3);
        assert!(stats.hardware_transfer_attempts <= 6);
    }

    #[test]
    fn seeks_recording_time_and_honors_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let a = video(dir.path(), 0, 2);
        video(dir.path(), 1, 2);
        let sequence = RecordingSequence::discover(a).unwrap();
        let mut reader = PairedReader::open(&sequence, Duration::from_millis(500)).unwrap();
        let pair = reader.next_pair(&AtomicBool::new(false)).unwrap().unwrap();
        assert_eq!(pair.chapter_index, 1);
        assert_eq!(pair.timestamp_micros, 500000);
        assert!(matches!(
            reader.next_pair(&AtomicBool::new(true)),
            Err(insta360_rs::Error::Cancelled)
        ));
    }

    #[test]
    fn missing_camera_frame_never_shifts_later_pair_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.insv");
        let output = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=64x64:rate=30:duration=0.4",
                "-filter_complex",
                "[0:v]split[a][b];[b]select='not(eq(n,5))'[filtered]",
                "-map",
                "[a]",
                "-map",
                "[filtered]",
                "-fps_mode",
                "passthrough",
                "-c:v",
                "mpeg4",
                "-bf",
                "2",
                "-threads",
                "1",
                "-f",
                "mp4",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        use std::io::Write;
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(&trailer(&metadata(0, 1, 1, "single")))
            .unwrap();
        let sequence = RecordingSequence::single(InputSet::discover(path).unwrap()).unwrap();
        let mut reader = PairedReader::open(&sequence, Duration::ZERO).unwrap();
        let cancel = AtomicBool::new(false);
        for _ in 0..5 {
            assert!(reader.next_pair(&cancel).unwrap().is_some());
        }
        let error = match reader.next_pair(&cancel) {
            Err(error) => error,
            _ => panic!("missing partner must fail"),
        };
        assert!(error.to_string().contains("not simultaneous"));
        let mut sampled =
            PairedReader::open_accelerated_range(&sequence, Duration::ZERO, sequence.duration)
                .unwrap();
        // An unmatched pair before the requested sample must still fail.
        assert!(matches!(
            sampled.next_pair_at_or_after(Duration::from_millis(300), &cancel),
            Err(insta360_rs::Error::InvalidMedia(message)) if message.contains("not simultaneous")
        ));
    }

    #[test]
    fn native_pair_identity_survives_a_rounded_up_display_timestamp() {
        let dir = tempfile::tempdir().unwrap();
        let path = video(dir.path(), 0, 1);
        let sequence = RecordingSequence::discover(path).unwrap();
        let cancel = AtomicBool::new(false);
        let mut reader = PairedReader::open(&sequence, Duration::ZERO).unwrap();
        reader.next_pair(&cancel).unwrap();
        reader.next_pair(&cancel).unwrap();
        let displayed = reader.next_pair(&cancel).unwrap().unwrap();
        assert_eq!(displayed.timestamp_micros, 66667);
        let mut reopened = PairedReader::open_at_pair(&sequence, displayed.identity()).unwrap();
        let saved = reopened.next_pair(&cancel).unwrap().unwrap();
        assert_eq!(displayed.identity(), saved.identity());
        assert_eq!(displayed.a.data(0), saved.a.data(0));
    }

    #[test]
    fn seeking_b_frames_keeps_the_previous_gop_for_both_lenses() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gop.insv");
        let output = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=64x64:rate=10:duration=1",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=64x64:rate=10:duration=1,hue=h=90",
                "-map",
                "0:v",
                "-map",
                "1:v",
                "-c:v",
                "mpeg4",
                "-g",
                "3",
                "-bf",
                "1",
                "-threads",
                "1",
                "-f",
                "mp4",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        use std::io::Write;
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(&trailer(&metadata(0, 1, 1, "gop")))
            .unwrap();
        let sequence = RecordingSequence::single(InputSet::discover(path).unwrap()).unwrap();
        let cancel = AtomicBool::new(false);
        let mut original = PairedReader::open(&sequence, Duration::ZERO).unwrap();
        let mut identities = Vec::new();
        while let Some(pair) = original.next_pair(&cancel).unwrap() {
            identities.push(pair.identity());
        }
        assert_eq!(identities.len(), 10);
        for start in 1..10 {
            let mut reader =
                PairedReader::open(&sequence, Duration::from_millis(start * 100)).unwrap();
            for expected in &identities[start as usize..] {
                assert_eq!(
                    reader.next_pair(&cancel).unwrap().unwrap().identity(),
                    *expected
                );
            }
            assert!(reader.next_pair(&cancel).unwrap().is_none());
            let expected = identities[start as usize];
            let mut exact = PairedReader::open_at_pair(&sequence, expected).unwrap();
            assert_eq!(
                exact.next_pair(&cancel).unwrap().unwrap().identity(),
                expected
            );
        }
    }

    #[test]
    fn forwards_original_audio_and_drains_a_clipped_tail_without_video_decode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audio.insv");
        let output = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=64x64:rate=30:duration=0.4",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=500:sample_rate=44100:duration=0.4",
                "-map",
                "0:v",
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-c:v",
                "mpeg4",
                "-bf",
                "2",
                "-c:a",
                "aac",
                "-threads",
                "1",
                "-f",
                "mp4",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        use std::io::Write;
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(&trailer(&metadata(0, 1, 1, "single")))
            .unwrap();
        let sequence = RecordingSequence::single(InputSet::discover(&path).unwrap()).unwrap();
        let cancel = AtomicBool::new(false);
        let mut reader = PairedReader::open(&sequence, Duration::ZERO).unwrap();
        reader.enable_audio();
        let mut forwarded = Vec::new();
        while let Some(pair) = reader.next_pair(&cancel).unwrap() {
            forwarded.extend(reader.take_audio_packets());
            if pair.timestamp_micros >= 200000 {
                break;
            }
        }
        reader
            .finish_audio(Duration::from_millis(200), &cancel)
            .unwrap();
        forwarded.extend(reader.take_audio_packets());
        assert!(!forwarded.is_empty());
        assert!(forwarded.iter().all(|(chapter, packet)| *chapter == 0
            && packet.stream() == 2
            && packet.pts().is_some()));
        let mut input = ffmpeg_next::format::input(&path).unwrap();
        let original = input
            .packets()
            .filter(|(stream, _)| stream.index() == 2)
            .map(|(_, packet)| (packet.pts(), packet.data().unwrap().to_vec()))
            .collect::<Vec<_>>();
        for ((_, packet), (pts, payload)) in forwarded.iter().zip(&original) {
            assert_eq!(packet.pts(), *pts);
            assert_eq!(packet.data().unwrap(), payload);
        }
        assert!(forwarded.last().unwrap().1.pts().unwrap() >= 8820);
    }
}
