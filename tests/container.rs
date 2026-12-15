use std::fs::File;
use std::io::{Cursor, Seek, SeekFrom, Write};
use std::time::Duration;

use insta360_rs::container::{
    CaptureOffsetVersion, CodecType, FileCategory, FileRotation, GuardDetectedType, ImuRange,
    InsvInspection, InsvMetadata, LensAccessoryType, OffsetState, PanoRecordTrackOrder,
    PanoRecordType, RecordedColorMode, StreamType, UnknownMetadataValue, VideoPtsMapType,
};
use insta360_rs::{probe, CameraModel, InputSet, InsvReader, RecordingSequence};
use tempfile::tempdir;

const MAGIC: &[u8; 32] = b"8db42d694ccc418790edff439fe026bf";

#[test]
fn unboxed_x4_v3_inspection_and_probe_use_the_declared_tail_boundary() {
    let mut metadata = Vec::new();
    protobuf_bytes(&mut metadata, 2, b"Insta360 X4");
    let boxed = x5_fixture_with_metadata(metadata);
    let extra_size = u32::from_le_bytes(
        boxed[boxed.len() - 40..boxed.len() - 36]
            .try_into()
            .unwrap(),
    ) as usize;
    let tail_start = boxed.len() - extra_size - 8;
    let mut fixture = boxed[..tail_start].to_vec();
    fixture.extend_from_slice(&boxed[tail_start + 8..]);

    let mut reader = InsvReader::new(Cursor::new(&fixture)).unwrap();
    let inspection = reader.inspect().expect("unboxed X4 V3 trailer");
    assert_eq!(
        inspection.metadata.camera_name.as_deref(),
        Some("Insta360 X4")
    );
    assert_eq!(inspection.video_tracks.len(), 2);
    assert_eq!(inspection.trailer.offset, tail_start as u64);
    assert_eq!(inspection.trailer.size, extra_size as u64);
    assert_eq!(inspection.trailer.record_count, 3);
    assert!(!inspection.boxes.iter().any(|item| item.kind == *b"inst"));
    assert_eq!(
        reader.metadata().unwrap().camera_name,
        inspection.metadata.camera_name
    );
    for record in reader.records().unwrap() {
        assert_eq!(
            reader.read_record_payload(&record, record.size).unwrap(),
            fixture[record.offset as usize..(record.offset + record.size) as usize]
        );
    }
    let directory = tempdir().unwrap();
    let path = directory.path().join("synthetic-x4.insv");
    std::fs::write(&path, fixture).unwrap();
    assert_eq!(
        probe(&InputSet::new(vec![path.clone()]).unwrap())
            .unwrap()
            .camera,
        CameraModel::X4
    );
    assert_eq!(
        RecordingSequence::discover(&path).unwrap().chapters.len(),
        1
    );
}

fn unbox_v3(mut boxed: Vec<u8>) -> Vec<u8> {
    let extra_size = u32::from_le_bytes(
        boxed[boxed.len() - 40..boxed.len() - 36]
            .try_into()
            .unwrap(),
    ) as usize;
    let start = boxed.len() - extra_size - 8;
    assert_eq!(&boxed[start + 4..start + 8], b"inst");
    boxed.drain(start..start + 8);
    boxed
}

#[test]
fn raw_v3_timing_and_inspection_never_read_the_preceding_mdat_payload() {
    let tail = fixture_with_record_region(vec![0, 3, 0, 0, 0, 0]);
    let prefix_length = bmff_box(*b"ftyp", b"isom\0\0\0\0isom").len();
    for boxed in [false, true] {
        let mut bytes = bmff_box(*b"ftyp", b"isom\0\0\0\0isom");
        bytes.extend(timing_movie(&[(2, 30), (1, 60)], 1_000, None, None, 3));
        let (file, media_end) =
            sparse_movie(&bytes, &tail[prefix_length + if boxed { 0 } else { 8 }..]);
        #[cfg(target_os = "linux")]
        let before = bytes_read_by_test_thread();
        let mut reader = InsvReader::new(file).unwrap();
        assert_eq!(reader.inspect().unwrap().trailer.offset, media_end);
        assert_eq!(
            reader.video_presentation_timestamps().unwrap(),
            [vec![0, 30_000, 60_000]]
        );
        assert_eq!(
            reader.records().unwrap()[0].offset,
            media_end + if boxed { 8 } else { 0 }
        );
        #[cfg(target_os = "linux")]
        assert!(bytes_read_by_test_thread() - before < 8192);
    }
}

#[test]
fn raw_v3_accepts_indexed_gaps_opaque_records_and_unused_directory_slots() {
    // Independent bytes: arbitrary padding and opaque payload, one matching
    // footer, one unused directory slot, then an entry relative to the raw tail.
    let mut region = vec![0xab; 13];
    region.extend_from_slice(b"opaque");
    region.extend_from_slice(&[7, 99, 6, 0, 0, 0]);
    region.extend_from_slice(&[0xcd; 17]);
    region.extend_from_slice(&[0; 10]);
    region.extend_from_slice(&[99, 7, 6, 0, 0, 0, 13, 0, 0, 0]);
    region.extend_from_slice(&[0, 0, 20, 0, 0, 0]);
    let bytes = unbox_v3(fixture_with_record_region(region));
    let tail_start = bmff_box(*b"ftyp", b"isom\0\0\0\0isom").len() as u64;
    let mut reader = InsvReader::new(Cursor::new(bytes)).unwrap();
    let inspected = reader.inspect().unwrap();
    assert_eq!(inspected.records.len(), 1);
    assert_eq!(inspected.records[0].offset, tail_start + 13);
    assert_eq!(
        reader
            .read_record_payload(&inspected.records[0], 6)
            .unwrap(),
        b"opaque"
    );
}

#[test]
fn v3_boundary_validation_rejects_nested_tails_and_damaged_wrappers() {
    for boxed in [false, true] {
        let bytes = fixture_with_record_region(vec![]);
        let bytes = if boxed { bytes } else { unbox_v3(bytes) };
        let prefix_length = bmff_box(*b"ftyp", b"isom\0\0\0\0isom").len();
        let tail = &bytes[prefix_length..];
        for size_zero in [false, true] {
            let mut nested = bytes[..prefix_length].to_vec();
            let mut media = bmff_box(*b"mdat", tail);
            if size_zero {
                media[..4].fill(0);
            }
            nested.extend(media);
            let mut reader = InsvReader::new(Cursor::new(nested)).unwrap();
            assert!(reader.inspect().is_err());
            assert!(reader.records().is_err());
            assert!(reader.video_presentation_timestamps().is_err());
        }
    }
    let baseline = fixture_with_record_region(vec![]);
    let inst_start = baseline.len() - 80;
    for size in [0_u32, 1, 7, 8, 79, 81] {
        let mut bytes = baseline.clone();
        bytes[inst_start..inst_start + 4].copy_from_slice(&size.to_be_bytes());
        assert!(
            InsvReader::new(Cursor::new(bytes))
                .unwrap()
                .inspect()
                .is_err(),
            "size={size}"
        );
    }
}

#[test]
fn bare_v3_can_follow_a_separate_nonempty_inst_box() {
    let mut bytes = unbox_v3(x5_fixture());
    let origin = bytes.len()
        - u32::from_le_bytes(
            bytes[bytes.len() - 40..bytes.len() - 36]
                .try_into()
                .unwrap(),
        ) as usize;
    // Even an 18-byte box is independent when its contents differ from
    // the ten zero bytes of a padded wrapper.
    let preceding = bmff_box(*b"inst", b"other data");
    bytes.splice(origin..origin, preceding.iter().copied());
    let inspection = InsvReader::new(Cursor::new(bytes))
        .unwrap()
        .inspect()
        .unwrap();
    assert_eq!(inspection.trailer.offset, (origin + preceding.len()) as u64);
    assert_eq!(inspection.records.len(), 3);
    assert_eq!(inspection.boxes.last().unwrap().kind, *b"inst");
}

#[test]
fn boxed_v3_padding_keeps_directory_offsets_relative_to_the_declared_origin() {
    let original = x5_fixture();
    let declared_size = u32::from_le_bytes(
        original[original.len() - 40..original.len() - 36]
            .try_into()
            .unwrap(),
    );
    let body = original.len() - declared_size as usize;
    let with_prefix = |padding: &[u8]| {
        let mut bytes = original.clone();
        bytes.splice(body..body, padding.iter().copied());
        let size = declared_size + 8 + padding.len() as u32;
        bytes[body - 8..body - 4].copy_from_slice(&size.to_be_bytes());
        bytes
    };
    let original = InsvReader::new(Cursor::new(&original))
        .unwrap()
        .inspect()
        .unwrap();
    let padded = InsvReader::new(Cursor::new(with_prefix(&[0; 10])))
        .unwrap()
        .inspect()
        .unwrap();
    assert_eq!(original.metadata, padded.metadata);
    assert_eq!(padded.trailer.offset, original.trailer.offset);
    assert_eq!(padded.trailer.size, original.trailer.size + 10);
    assert_eq!(original.records.len(), padded.records.len());
    for (before, after) in original.records.iter().zip(padded.records) {
        assert_eq!(
            (before.id, before.size, before.offset + 10),
            (after.id, after.size, after.offset)
        );
    }
    for padding in [&[0; 9][..], &[0; 11], &[1; 10]] {
        assert!(InsvReader::new(Cursor::new(with_prefix(padding)))
            .unwrap()
            .inspect()
            .is_err());
    }
    let mut truncated_wrapper = with_prefix(&[0; 10]);
    truncated_wrapper[body - 8..body - 4].copy_from_slice(&18_u32.to_be_bytes());
    let mut reader = InsvReader::new(Cursor::new(truncated_wrapper)).unwrap();
    assert!(reader.inspect().is_err());
    assert!(reader.records().is_err());
}

#[test]
fn raw_v3_rejects_invalid_terminal_lengths_and_indexed_footers() {
    for length in [0_u32, 71, u32::MAX] {
        let mut bytes = unbox_v3(fixture_with_record_region(vec![]));
        let offset = bytes.len() - 40;
        bytes[offset..offset + 4].copy_from_slice(&length.to_le_bytes());
        assert!(InsvReader::new(Cursor::new(bytes))
            .unwrap()
            .records()
            .is_err());
    }
    let baseline = unbox_v3(x5_fixture());
    let index_start = baseline.len() - 72 - 6 - 310;
    for relative_byte in [2, 6] {
        let mut bytes = baseline.clone();
        // Mismatch the metadata length or move its offset outside the tail.
        let offset = index_start + 10 + relative_byte;
        bytes[offset..offset + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(InsvReader::new(Cursor::new(bytes))
            .unwrap()
            .records()
            .is_err());
    }
    let mut bytes = baseline;
    let extra_size = u32::from_le_bytes(
        bytes[bytes.len() - 40..bytes.len() - 36]
            .try_into()
            .unwrap(),
    ) as usize;
    let payload_start = bytes.len() - extra_size;
    let metadata_size = u32::from_le_bytes(
        bytes[index_start + 12..index_start + 16]
            .try_into()
            .unwrap(),
    ) as usize;
    bytes[payload_start + metadata_size] ^= 1;
    assert!(InsvReader::new(Cursor::new(bytes))
        .unwrap()
        .records()
        .is_err());
}

#[test]
fn audio_handlers_are_counted_without_requiring_audio_packets_or_codec_headers() {
    let original = x5_fixture();
    let inspect = |data| {
        InsvReader::new(Cursor::new(data))
            .unwrap()
            .inspect()
            .unwrap()
    };
    let reference = inspect(original.clone());
    assert_eq!(reference.audio_track_count, 0);
    let moov = reference
        .boxes
        .iter()
        .find(|item| item.kind == *b"moov")
        .unwrap();
    let start = moov.offset as usize;
    let end = start + moov.size as usize;
    let mut payload = original[start + 8..end].to_vec();
    for kind in [b"soun", b"meta", b"soun"] {
        let mut handler = vec![0; 8];
        handler.extend_from_slice(kind);
        payload.extend_from_slice(&bmff_box(
            *b"trak",
            &bmff_box(*b"mdia", &bmff_box(*b"hdlr", &handler)),
        ));
    }
    let mut with_audio = original[..start].to_vec();
    with_audio.extend_from_slice(&bmff_box(*b"moov", &payload));
    with_audio.extend_from_slice(&original[end..]);
    let actual = inspect(with_audio);
    assert_eq!(actual.audio_track_count, 2);
    assert_eq!(actual.video_tracks, reference.video_tracks);
    assert_eq!(actual.duration, reference.duration);
    assert_eq!(actual.fps, reference.fps);
}

#[test]
fn parses_indexed_x5_container_without_scanning_media_payloads() {
    let fixture = x5_fixture();
    let mut reader = InsvReader::new(Cursor::new(fixture)).expect("reader");
    let inspection = reader.inspect().expect("inspection");

    assert_eq!(inspection.trailer.version, 3);
    assert_eq!(inspection.trailer.record_count, 3);
    assert_eq!(
        inspection
            .records
            .iter()
            .map(|record| record.id)
            .collect::<Vec<_>>(),
        vec![1, 3, 4]
    );
    assert_eq!(
        inspection.metadata.camera_name.as_deref(),
        Some("Insta360 X5")
    );
    assert_eq!(inspection.metadata.serial.as_deref(), Some("TEST-X5-0001"));
    assert_eq!(
        inspection.metadata.firmware.as_deref(),
        Some("v1.2.3_build4")
    );
    assert_eq!(inspection.metadata.gyro_sample_count, 2);
    assert_eq!(inspection.metadata.exposure_sample_count, 2);
    assert_eq!(inspection.metadata.first_frame_timestamp, Some(1_000_000));
    assert_eq!(inspection.metadata.gyro_timestamp_adjust_ms, Some(1.5));
    assert_eq!(inspection.metadata.rolling_shutter_time, Some(12.5));
    assert_eq!(inspection.metadata.has_gyro_timestamp_adjust, Some(true));
    assert_eq!(inspection.metadata.timelapse_interval, Some(2_500));
    assert_eq!(
        inspection.metadata.timelapse_interval_is_milliseconds,
        Some(false)
    );
    assert_eq!(inspection.metadata.timelapse_interval_ms, Some(2_500));
    assert_eq!(
        inspection.metadata.video_pts_map_type,
        Some(VideoPtsMapType::ReadingInExposureFile)
    );
    assert_eq!(inspection.metadata.file_duration_tailor_time_ms, Some(25));
    assert_eq!(inspection.metadata.blend_angle, Some(183));
    assert_eq!(
        inspection.metadata.file_category,
        Some(FileCategory::DoubleFisheyePanorama)
    );
    assert_eq!(
        inspection.metadata.file_rotation,
        Some(FileRotation::Degrees0)
    );
    assert_eq!(
        inspection.metadata.stream_type,
        Some(StreamType::DualStreamTracks)
    );
    assert_eq!(inspection.metadata.codec_type, Some(CodecType::H265));
    assert_eq!(
        inspection.metadata.capture_offset_version,
        Some(CaptureOffsetVersion::V6)
    );
    assert_eq!(
        inspection.metadata.offset_state,
        Some(OffsetState::Automatic)
    );
    assert_eq!(
        inspection.metadata.guard_detected_type,
        Some(GuardDetectedType::Glass)
    );
    assert_eq!(
        inspection.metadata.pano_record_type,
        Some(PanoRecordType::MultiTrack)
    );
    assert_eq!(
        inspection.metadata.pano_record_track_order,
        Some(PanoRecordTrackOrder::Track0IsStream10)
    );
    assert_eq!(inspection.metadata.video_track_count, Some(2));
    assert_eq!(inspection.metadata.reverse_video_track_order, Some(true));
    assert_eq!(inspection.metadata.expected_bitrate, Some(120_000_000));
    assert_eq!(inspection.metadata.is_pre_recorded, Some(true));
    assert_eq!(
        inspection.metadata.lens_accessory_type,
        Some(LensAccessoryType::BlackMistFilter)
    );
    assert_eq!(inspection.metadata.p3_fake_on, Some(true));
    let crop = inspection
        .metadata
        .crop_window
        .as_ref()
        .expect("crop window");
    assert_eq!(
        (
            crop.source_width,
            crop.source_height,
            crop.destination_width,
            crop.destination_height,
            crop.x_offset,
            crop.y_offset,
        ),
        (5_888, 2_944, 5_760, 2_880, -64, 32)
    );
    assert_eq!(crop.unknown_fields.len(), 1);
    assert_eq!(crop.unknown_fields[0].number, 7);
    assert_eq!(
        inspection.metadata.imu_range,
        Some(ImuRange {
            accelerometer_g: 32.0,
            gyroscope_degrees_per_second: 2_000.0,
        })
    );
    assert_eq!(
        inspection
            .metadata
            .offsets
            .iter()
            .map(|offset| (offset.version, offset.original))
            .collect::<Vec<_>>(),
        vec![(1, false), (2, false), (3, false), (6, false)]
    );
    assert_eq!(
        inspection
            .metadata
            .profiles
            .iter()
            .map(|profile| profile.name.as_str())
            .collect::<Vec<_>>(),
        vec!["InvisibleDiveWater", "bare"]
    );
    assert_eq!(inspection.video_tracks.len(), 2);
    assert!(inspection
        .video_tracks
        .iter()
        .all(|track| track.width == 2880 && track.height == 2880 && track.codec == "hvc1"));
    assert_eq!(inspection.duration, Some(Duration::from_millis(10_010)));
    assert!((inspection.fps.expect("fps") - 29.970_029_970_029_97).abs() < 1e-9);

    assert_eq!(inspection.metadata.unknown_fields.len(), 4);
    assert_eq!(inspection.metadata.unknown_fields[0].number, 300);
    assert_eq!(
        inspection.metadata.unknown_fields[0].value,
        UnknownMetadataValue::Varint(42)
    );
    assert_eq!(
        inspection.metadata.unknown_fields[1].value,
        UnknownMetadataValue::Fixed64(0x0102_0304_0506_0708)
    );
    assert_eq!(
        inspection.metadata.unknown_fields[2].value,
        UnknownMetadataValue::LengthDelimited(vec![9, 8, 7])
    );
    assert_eq!(
        inspection.metadata.unknown_fields[3].value,
        UnknownMetadataValue::Fixed32(0xaabb_ccdd)
    );
}

#[test]
fn reads_explicit_ilog_capture_mode_without_conflating_legacy_gamma() {
    // ExtraMetadata 212 (wire 2), ShootingParamInfo 8 (wire 0), ILOG enum 2.
    // Uninterpreted fields 1 and 15 share the same preserved submessage.
    let shooting = [0x08, 0x01, 0x40, 0x02, 0x78, 0x07];
    let mut wire = vec![0xa2, 0x0d, 0x06];
    wire.extend_from_slice(&shooting);
    // Legacy ExtraMetadata.gamma_mode is tag 22, wire 2.
    wire.extend_from_slice(b"\xb2\x01\x03log");
    let metadata = parse_fixture_metadata(wire);

    assert_eq!(metadata.gamma_mode.as_deref(), Some("log"));
    assert_eq!(metadata.recorded_color_mode, Some(RecordedColorMode::ILog));
    assert!(!metadata.recorded_color_mode_invalid);
    assert!(metadata
        .unknown_fields
        .iter()
        .any(|field| field.number == 212
            && field.value == UnknownMetadataValue::LengthDelimited(shooting.to_vec())));

    let legacy_only = parse_fixture_metadata(b"\xb2\x01\x03log".to_vec());
    assert_eq!(legacy_only.gamma_mode.as_deref(), Some("log"));
    assert_eq!(legacy_only.recorded_color_mode, None);
    assert!(!legacy_only.recorded_color_mode_invalid);
    let absent = parse_fixture_metadata(Vec::new());
    assert_eq!(absent.gamma_mode, None);
    assert_eq!(absent.recorded_color_mode, None);
    assert!(!absent.recorded_color_mode_invalid);
}

#[test]
fn retains_signed_first_frame_camera_timestamps() {
    for timestamp in [i64::MIN, -1_000_000, -1, 0, i64::MAX] {
        let mut wire = Vec::new();
        protobuf_varint(&mut wire, 24, timestamp as u64);
        let metadata = parse_fixture_metadata(wire);
        assert_eq!(metadata.first_frame_timestamp, Some(timestamp));
        assert!(metadata.unknown_fields.is_empty());
    }
}

#[test]
fn retains_unknown_capture_color_enums_without_selecting_ilog() {
    for (raw, expected) in [
        (0, RecordedColorMode::Unknown),
        (1, RecordedColorMode::Standard),
        (2, RecordedColorMode::ILog),
        (3, RecordedColorMode::Dolby),
        (77, RecordedColorMode::Other(77)),
        (u32::MAX, RecordedColorMode::Other(u32::MAX)),
    ] {
        let mut shooting = Vec::new();
        protobuf_varint(&mut shooting, 8, u64::from(raw));
        let mut wire = Vec::new();
        protobuf_bytes(&mut wire, 212, &shooting);
        let metadata = parse_fixture_metadata(wire);

        assert_eq!(metadata.recorded_color_mode, Some(expected));
        assert!(!metadata.recorded_color_mode_invalid);
        assert_eq!(expected.raw_value(), raw);
        assert_eq!(metadata.unknown_fields.len(), 1);
        assert_eq!(
            metadata.unknown_fields[0].value,
            UnknownMetadataValue::LengthDelimited(shooting),
        );
    }
}

#[test]
fn conflicting_or_malformed_color_declarations_cannot_enable_ilog() {
    let mut overflowing = Vec::new();
    protobuf_varint(&mut overflowing, 8, u64::from(u32::MAX) + 1);
    // An overflowing ten-byte varint must not truncate back to ILOG=2.
    let overflowing_varint = vec![
        0x40, 0x82, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x02,
    ];
    for shooting in [
        vec![0x40],                      // Truncated enum varint.
        vec![0x42, 0x01, 0x02],          // Color field has wire type 2.
        vec![0x40, 0x02, 0x40, 0x01],    // Conflicting nested duplicates.
        vec![0x40, 0x01, 0x40, 0x02],    // Reverse order must also be ambiguous.
        vec![0x40, 0x02, 0x42, 0x01, 2], // Wrong wire after a valid I-Log value.
        vec![0x40, 0x02, 0x00],          // Malformed unrelated nested field.
        overflowing,
        overflowing_varint,
    ] {
        let mut wire = Vec::new();
        protobuf_bytes(&mut wire, 212, &shooting);
        let metadata = parse_fixture_metadata(wire);
        assert_eq!(metadata.recorded_color_mode, None, "{shooting:?}");
        assert!(metadata.recorded_color_mode_invalid, "{shooting:?}");
        assert_eq!(
            metadata.unknown_fields[0].value,
            UnknownMetadataValue::LengthDelimited(shooting),
        );
    }

    for second in [vec![0x40, 0x01], vec![0x40, 0x4d], vec![0x40]] {
        for reverse in [false, true] {
            let mut first = vec![0x40, 0x02];
            let mut second = second.clone();
            if reverse {
                std::mem::swap(&mut first, &mut second);
            }
            let mut wire = Vec::new();
            protobuf_bytes(&mut wire, 212, &first);
            protobuf_bytes(&mut wire, 212, &second);
            let metadata = parse_fixture_metadata(wire);
            assert_eq!(metadata.recorded_color_mode, None);
            assert!(metadata.recorded_color_mode_invalid);
            assert_eq!(metadata.unknown_fields.len(), 2);
        }
    }

    let mut wrong_outer_wire = vec![0xa2, 0x0d, 0x02, 0x40, 0x02];
    protobuf_varint(&mut wrong_outer_wire, 212, 2);
    let metadata = parse_fixture_metadata(wrong_outer_wire);
    assert_eq!(metadata.recorded_color_mode, None);
    assert!(metadata.recorded_color_mode_invalid);
}

#[test]
fn invalid_capture_color_remains_distinct_from_absence_with_ilog_gamma() {
    for shooting in [
        vec![0x40, 0x02, 0x40, 0x01],
        vec![0x40, 0x01, 0x40, 0x02],
        vec![0x40],
        vec![0x42, 0x01, 0x02],
    ] {
        let mut wire = Vec::new();
        protobuf_bytes(&mut wire, 22, b"I_Log");
        protobuf_bytes(&mut wire, 212, &shooting);
        let metadata = parse_fixture_metadata(wire);

        assert_eq!(metadata.gamma_mode.as_deref(), Some("I_Log"));
        assert_eq!(metadata.recorded_color_mode, None);
        assert!(metadata.recorded_color_mode_invalid);
        assert!(metadata
            .unknown_fields
            .iter()
            .any(|field| field.number == 212
                && field.value == UnknownMetadataValue::LengthDelimited(shooting.clone())));
    }

    for shooting in [vec![], vec![0x08, 0x01]] {
        let mut wire = Vec::new();
        protobuf_bytes(&mut wire, 22, b"I_Log");
        protobuf_bytes(&mut wire, 212, &shooting);
        let metadata = parse_fixture_metadata(wire);

        assert_eq!(metadata.gamma_mode.as_deref(), Some("I_Log"));
        assert_eq!(metadata.recorded_color_mode, None);
        assert!(!metadata.recorded_color_mode_invalid);
    }
}

#[test]
fn identical_color_duplicates_and_unrelated_shooting_fields_merge() {
    let mut wire = Vec::new();
    protobuf_bytes(&mut wire, 212, &[0x40, 0x02, 0x40, 0x02]);
    protobuf_bytes(&mut wire, 212, &[0x40, 0x02]);
    protobuf_bytes(&mut wire, 212, &[0x08, 0x01]);
    protobuf_bytes(&mut wire, 212, &[]);
    let metadata = parse_fixture_metadata(wire);

    assert_eq!(metadata.recorded_color_mode, Some(RecordedColorMode::ILog));
    assert_eq!(metadata.unknown_fields.len(), 4);
    assert!(!metadata.recorded_color_mode_invalid);
}

#[test]
fn gamma_labels_preserve_raw_text_and_reject_ambiguous_declarations() {
    for gamma in ["", "linear", "log", "I_Log", "future-gamma"] {
        let mut wire = Vec::new();
        protobuf_bytes(&mut wire, 22, gamma.as_bytes());
        protobuf_bytes(&mut wire, 22, gamma.as_bytes());
        let metadata = parse_fixture_metadata(wire);
        assert_eq!(metadata.gamma_mode.as_deref(), Some(gamma));
        assert_eq!(metadata.recorded_color_mode, None);
        assert_eq!(metadata.unknown_fields.len(), 2);
    }
    for second in [b"linear".as_slice(), &[0xff]] {
        let mut wire = Vec::new();
        protobuf_bytes(&mut wire, 22, b"log");
        protobuf_bytes(&mut wire, 22, second);
        let metadata = parse_fixture_metadata(wire);
        assert_eq!(metadata.gamma_mode, None);
        assert_eq!(metadata.unknown_fields.len(), 2);
    }
    let mut wire = Vec::new();
    protobuf_bytes(&mut wire, 22, b"log");
    protobuf_varint(&mut wire, 22, 2);
    let metadata = parse_fixture_metadata(wire);
    assert_eq!(metadata.gamma_mode, None);
    assert_eq!(metadata.unknown_fields.len(), 2);
}

#[test]
fn rejects_semantically_invalid_crop_without_losing_its_payload() {
    let mut metadata = metadata_record();
    let mut invalid_crop = Vec::new();
    protobuf_varint(&mut invalid_crop, 1, 0);
    protobuf_varint(&mut invalid_crop, 2, 2_944);
    protobuf_varint(&mut invalid_crop, 3, 5_760);
    protobuf_varint(&mut invalid_crop, 4, 2_880);
    protobuf_bytes(&mut metadata, 27, &invalid_crop);

    let mut reader =
        InsvReader::new(Cursor::new(x5_fixture_with_metadata(metadata))).expect("reader");
    let parsed = reader.metadata().expect("metadata");

    assert_eq!(parsed.crop_window, None);
    assert!(parsed.unknown_fields.iter().any(|field| field.number == 27
        && matches!(
            &field.value,
            UnknownMetadataValue::LengthDelimited(value) if value == &invalid_crop
        )));
}

#[test]
fn rejects_protobuf_field_numbers_beyond_the_schema_limit() {
    let mut metadata = Vec::new();
    protobuf_varint(&mut metadata, 1 << 29, 1);
    let mut reader =
        InsvReader::new(Cursor::new(x5_fixture_with_metadata(metadata))).expect("reader");

    let error = reader
        .metadata()
        .expect_err("invalid field number must fail");
    assert!(error.to_string().contains("invalid field number"));
}

#[test]
fn bounds_unknown_field_retention_by_limiting_field_count() {
    let mut metadata = Vec::new();
    for _ in 0..=65_536 {
        protobuf_varint(&mut metadata, 300, 1);
    }
    let mut reader =
        InsvReader::new(Cursor::new(x5_fixture_with_metadata(metadata))).expect("reader");

    let error = reader
        .metadata()
        .expect_err("excessive field count must fail");
    assert!(error.to_string().contains("field count"));
}

#[test]
fn probe_flattens_public_media_information() {
    let directory = tempdir().expect("tempdir");
    let path = directory.path().join("VID_20260907_120000_00_001.insv");
    std::fs::write(&path, x5_fixture()).expect("fixture");

    let inputs = InputSet::new(vec![path.clone()]).expect("input set");
    let info = probe(&inputs).expect("probe");

    assert_eq!(info.inputs, vec![path]);
    assert_eq!(info.camera, CameraModel::X5);
    assert_eq!(info.offset_versions, vec![1, 2, 3, 6]);
    assert_eq!(info.video_tracks.len(), 2);
    assert_eq!(info.gyro_sample_count, 2);
    assert!(info
        .optical_profiles
        .contains(&"InvisibleDiveWater".to_owned()));
}

#[test]
fn discovers_and_orders_legacy_pairs() {
    let directory = tempdir().expect("tempdir");
    let primary = directory.path().join("VID_20260907_120000_00_001.insv");
    let secondary = directory.path().join("VID_20260907_120000_10_001.insv");
    File::create(&primary).expect("primary");
    File::create(&secondary).expect("secondary");

    let inputs = InputSet::discover(&secondary).expect("discovery");

    assert_eq!(inputs.paths(), &[primary, secondary]);
}

#[test]
fn rejects_mismatched_legacy_pairs() {
    let directory = tempdir().expect("tempdir");
    let primary = directory.path().join("VID_20260907_120000_00_001.insv");
    let secondary = directory.path().join("VID_20260907_120001_10_001.insv");
    File::create(&primary).expect("primary");
    File::create(&secondary).expect("secondary");

    let error = InputSet::new(vec![secondary, primary]).expect_err("mismatch must fail");

    assert!(error.to_string().contains("same `_00_`/`_10_` recording"));
}

#[test]
fn rejects_a_record_index_that_points_outside_the_trailer() {
    let mut fixture = x5_fixture();
    let index_start = fixture.len() - 72 - 6 - 310;
    let gyro_entry = index_start + 3 * 10;
    fixture[gyro_entry + 6..gyro_entry + 10].copy_from_slice(&u32::MAX.to_le_bytes());

    let mut reader = InsvReader::new(Cursor::new(fixture)).expect("reader");
    let error = reader.inspect().expect_err("invalid index must fail");

    assert!(error
        .to_string()
        .contains("record extends into the trailer index"));
}

#[test]
fn rejects_records_inside_the_index_even_when_their_footer_matches() {
    let mut index = vec![0; 20];
    index[0] = 7;
    index[6..10].copy_from_slice(&10_u32.to_le_bytes());
    // This zero-length record's matching footer is inside the second index slot.
    index[10..16].copy_from_slice(&[0, 7, 0, 0, 0, 0]);
    index.extend_from_slice(&[0, 0, 20, 0, 0, 0]);
    let mut reader = InsvReader::new(Cursor::new(fixture_with_record_region(index))).unwrap();
    let error = reader
        .records()
        .expect_err("index bytes are not record payloads");
    assert!(error
        .to_string()
        .contains("record extends into the trailer index"));
}

#[test]
fn rejects_duplicate_and_overlapping_index_ranges() {
    for duplicate in [false, true] {
        let mut fixture = x5_fixture();
        let index_start = fixture.len() - 72 - 6 - 310;
        let entry_start = index_start + 7 * 10;
        if duplicate {
            let metadata_entry = fixture[index_start + 10..index_start + 20].to_vec();
            fixture[entry_start..entry_start + 10].copy_from_slice(&metadata_entry);
        } else {
            let gyro_entry = index_start + 3 * 10;
            let gyro_offset =
                u32::from_le_bytes(fixture[gyro_entry + 6..gyro_entry + 10].try_into().unwrap());
            let trailer_size = u32::from_le_bytes(
                fixture[fixture.len() - 40..fixture.len() - 36]
                    .try_into()
                    .unwrap(),
            ) as usize;
            let payload_start = fixture.len() - trailer_size;
            let offset = gyro_offset + 10;
            fixture[payload_start + offset as usize..payload_start + offset as usize + 6]
                .copy_from_slice(&[0, 7, 0, 0, 0, 0]);
            fixture[entry_start] = 7;
            fixture[entry_start + 6..entry_start + 10].copy_from_slice(&offset.to_le_bytes());
        }
        let error = InsvReader::new(Cursor::new(fixture))
            .unwrap()
            .records()
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("overlapping or duplicate record ranges"));
    }
}

#[test]
fn sequential_records_reject_partial_prefixes() {
    for boxed in [false, true] {
        for prefix_length in 0..6 {
            let mut region = vec![0xaa; prefix_length];
            region.extend_from_slice(&[0, 3, 0, 0, 0, 0]);
            let fixture = fixture_with_record_region(region);
            let fixture = if boxed { fixture } else { unbox_v3(fixture) };
            let records = InsvReader::new(Cursor::new(fixture)).unwrap().records();
            if prefix_length == 0 {
                assert_eq!(records.unwrap().len(), 1);
            } else {
                assert!(records
                    .unwrap_err()
                    .to_string()
                    .contains("partial record prefix"));
            }
        }
    }
}

#[test]
fn v3_reader_accepts_empty_tails_and_requires_both_directory_marker_bytes() {
    for boxed in [false, true] {
        for region in [vec![], vec![0, 0, 0, 0, 0, 0]] {
            let fixture = fixture_with_record_region(region);
            let fixture = if boxed { fixture } else { unbox_v3(fixture) };
            let mut reader = InsvReader::new(Cursor::new(fixture)).unwrap();
            assert!(reader.records().unwrap().is_empty());
            assert_eq!(reader.inspect().unwrap().trailer.record_count, 0);
        }
    }
    let region = vec![0xff, 9, 0, 1, 0, 0, 0];
    let mut reader = InsvReader::new(Cursor::new(fixture_with_record_region(region))).unwrap();
    let records = reader.records().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(
        (records[0].id, records[0].format, records[0].size),
        (0, 9, 1)
    );
}

#[test]
fn typed_v3_reader_rejects_unknown_trailer_versions_as_unsupported() {
    for version in [0_u32, 4, 256] {
        let mut fixture = x5_fixture();
        let version_offset = fixture.len() - 36;
        fixture[version_offset..version_offset + 4].copy_from_slice(&version.to_le_bytes());
        let error = InsvReader::new(Cursor::new(fixture))
            .unwrap()
            .records()
            .unwrap_err();
        assert!(matches!(error, insta360_rs::Error::MissingCapability(_)));
    }
}

fn fixture_with_record_region(mut payload: Vec<u8>) -> Vec<u8> {
    let size = payload.len() as u32 + 72;
    payload.extend_from_slice(&[0; 32]);
    payload.extend_from_slice(&size.to_le_bytes());
    payload.extend_from_slice(&3_u32.to_le_bytes());
    payload.extend_from_slice(MAGIC);
    let mut fixture = bmff_box(*b"ftyp", b"isom\0\0\0\0isom");
    fixture.extend_from_slice(&bmff_box(*b"inst", &payload));
    fixture
}

#[test]
fn conflicting_metadata_records_never_select_a_clock_or_projection_by_position() {
    let mut first = Vec::new();
    protobuf_bytes(&mut first, 2, b"Insta360 X6");
    protobuf_varint(&mut first, 32, 2);
    let mut second = first.clone();
    *second.last_mut().unwrap() = 1;
    for indexed in [true, false] {
        for originals in [[&first, &second], [&second, &first], [&first, &first]] {
            let mut payload = Vec::new();
            let mut index = Vec::new();
            for bytes in originals {
                let size = (bytes.len() as u32).to_le_bytes();
                index.extend([1, 1]);
                index.extend(size);
                index.extend((payload.len() as u32).to_le_bytes());
                payload.extend_from_slice(bytes);
                payload.extend([1, 1]);
                payload.extend(size);
            }
            if indexed {
                payload.extend(&index);
                payload.extend([0, 0]);
                payload.extend((index.len() as u32).to_le_bytes());
            }
            let mut reader =
                InsvReader::new(Cursor::new(fixture_with_record_region(payload))).unwrap();
            let inspection = reader.inspect().unwrap();
            let conflicts = originals[0] != originals[1];
            assert_eq!(inspection.metadata.ambiguous_metadata, conflicts);
            assert_eq!(inspection.metadata.has_unsupported_projection(), conflicts);
            assert_eq!(inspection.supports_realtime_clock(), !conflicts);
            assert_eq!(reader.metadata().unwrap(), inspection.metadata);
            let mut records = reader.records().unwrap();
            records.sort_by_key(|record| record.offset);
            assert_eq!(records.len(), 2);
            for (record, original) in records.iter().zip(originals) {
                assert_eq!(
                    &reader.read_record_payload(record, record.size).unwrap(),
                    original
                );
            }
        }
    }
}

#[test]
fn sensor_metadata_rejects_invalid_imu_scaling_without_defaulting_the_record() {
    use insta360_rs::motion::{decode_motion_record, profile::CameraMotionProfile};
    let mut source = Vec::new();
    protobuf_bytes(&mut source, 2, b"Insta360 X5");
    protobuf_varint(&mut source, 62, 1);
    let parse = |range: &[u8]| {
        let mut wire = source.clone();
        protobuf_bytes(&mut wire, 65, range);
        parse_fixture_metadata(wire)
    };
    let mut valid = Vec::new();
    protobuf_varint(&mut valid, 1, 32);
    protobuf_varint(&mut valid, 2, 2000);
    let mut repeated = valid.clone();
    protobuf_varint(&mut repeated, 2, 2000);
    assert_eq!(parse(&repeated).imu_range, parse(&valid).imu_range);
    assert!(CameraMotionProfile::from_metadata(&parse(&valid)).is_ok());
    let sample = [0u8; 20];
    assert!(decode_motion_record(&sample, &parse_fixture_metadata(source.clone())).is_ok());

    let mut conflict = valid.clone();
    protobuf_varint(&mut conflict, 1, 16);
    let mut oversized = Vec::new();
    protobuf_varint(&mut oversized, 1, 32);
    protobuf_varint(&mut oversized, 2, 1 << 32);
    let mut wrong_wire = valid.clone();
    protobuf_bytes(&mut wrong_wire, 2, &[0]);
    for bytes in [oversized, conflict, wrong_wire, Vec::new()] {
        let metadata = parse(&bytes);
        assert_eq!(metadata.imu_range, None);
        assert!(metadata
            .unknown_fields
            .iter()
            .any(|field| field.number == 65
                && field.value == UnknownMetadataValue::LengthDelimited(bytes.clone())));
        assert!(CameraMotionProfile::from_metadata(&metadata).is_err());
        assert!(decode_motion_record(&sample, &metadata).is_err());
    }
}

#[test]
fn sensor_metadata_rejects_invalid_crop_geometry_without_truncating_offsets() {
    let mut base = Vec::new();
    for (index, dimension) in [7744, 7744, 7680, 7680].into_iter().enumerate() {
        protobuf_varint(&mut base, index as u64 + 1, dimension);
    }
    let parse = |crop: &[u8]| {
        let mut wire = Vec::new();
        protobuf_bytes(&mut wire, 27, crop);
        parse_fixture_metadata(wire)
    };
    for offset in [u64::MAX, u64::from(u32::MAX)] {
        let mut valid = base.clone();
        protobuf_varint(&mut valid, 5, offset);
        protobuf_varint(&mut valid, 5, offset);
        assert_eq!(parse(&valid).crop_window.unwrap().x_offset, -1);
    }
    for (field, value) in [(5, 1 << 32), (6, 1 << 32), (1, 8000)] {
        let mut crop = base.clone();
        protobuf_varint(&mut crop, field, value);
        let metadata = parse(&crop);
        assert_eq!(metadata.crop_window, None);
        assert!(metadata
            .unknown_fields
            .iter()
            .any(|field| field.number == 27
                && field.value == UnknownMetadataValue::LengthDelimited(crop.clone())));
    }
}

#[test]
fn sensor_metadata_rejects_overflowed_duration_and_blend_angle() {
    let mut wire = Vec::new();
    protobuf_varint(&mut wire, 127, (1 << 32) + 25);
    protobuf_varint(&mut wire, 128, (1 << 32) + 183);
    let metadata = parse_fixture_metadata(wire);
    assert_eq!(metadata.file_duration_tailor_time_ms, None);
    assert_eq!(metadata.blend_angle, None);
    assert_eq!(metadata.unknown_fields.len(), 2);
}

#[test]
fn sensor_metadata_cannot_select_native_firmware_by_duplicate_order() {
    for firmware in [["other", "v1.2.36"], ["v1.2.36", "other"], ["v1.2.36"; 2]] {
        let mut wire = Vec::new();
        for value in firmware {
            protobuf_bytes(&mut wire, 3, value.as_bytes());
        }
        let metadata = parse_fixture_metadata(wire);
        assert_eq!(metadata.firmware.is_none(), firmware[0] != firmware[1]);
        assert!(!metadata.ambiguous_metadata);
    }
}

#[test]
fn sample_inventory_counts_only_known_layouts_independent_of_record_order() {
    let mut metadata = Vec::new();
    protobuf_varint(&mut metadata, 62, 1);
    let mut records = [
        (1, 1, metadata),
        (3, 0, vec![0; 20]),
        (3, 0, vec![0; 40]),
        (3, 1, vec![0; 80]),
        (4, 0, vec![0; 16]),
        (12, 0, vec![0; 32]),
        (12, 1, vec![0; 64]),
    ];
    for _ in 0..2 {
        let mut payload = Vec::new();
        for (id, format, bytes) in &records {
            payload.extend_from_slice(bytes);
            payload.extend([*format, *id]);
            payload.extend((bytes.len() as u32).to_le_bytes());
        }
        let mut reader = InsvReader::new(Cursor::new(fixture_with_record_region(payload))).unwrap();
        let inspection = reader.inspect().unwrap();
        assert_eq!(inspection.records.len(), records.len());
        assert_eq!(inspection.metadata.gyro_sample_count, 3);
        assert_eq!(inspection.metadata.exposure_sample_count, 3);
        assert_eq!(reader.metadata().unwrap(), inspection.metadata);
        records.reverse();
    }
}

#[test]
fn malformed_projection_and_layout_declarations_cannot_inherit_two_track_defaults() {
    for tag in [32, 79, 80, 129, 130, 131] {
        let mut source = Vec::new();
        protobuf_bytes(&mut source, 2, b"Insta360 X5");
        if tag != 131 {
            protobuf_varint(&mut source, 131, 3);
        }
        if tag != 80 {
            protobuf_varint(&mut source, 80, 2);
        }
        assert!(parse_fixture_metadata(source.clone()).supports_ai_stitching());
        for wrong_wire in [true, false] {
            let mut wire = source.clone();
            if wrong_wire {
                protobuf_bytes(&mut wire, tag, &[1]);
            } else {
                protobuf_varint(&mut wire, tag, 1 << 32);
            }
            let metadata = parse_fixture_metadata(wire);
            assert!(metadata.has_unsupported_projection(), "tag {tag}");
            assert_eq!(metadata.reverse_video_track_order, None);
            assert!(!metadata.supports_ai_stitching());
            assert!(metadata
                .unknown_fields
                .iter()
                .any(|f| u64::from(f.number) == tag));
        }
    }
    for tag in [32, 80] {
        let mut wire = Vec::new();
        protobuf_varint(&mut wire, tag, 99);
        assert!(parse_fixture_metadata(wire).has_unsupported_projection());
    }
}

#[test]
fn conflicting_singular_layout_and_clock_fields_are_never_last_value_wins() {
    for tag in [24, 62, 64, 79, 80, 129, 130, 131, 132] {
        for values in [[1, 2], [2, 1], [1, 1]] {
            let mut wire = Vec::new();
            for value in values {
                protobuf_varint(&mut wire, tag, value);
            }
            let metadata = parse_fixture_metadata(wire);
            assert_eq!(metadata.ambiguous_metadata, values[0] != values[1]);
            if metadata.ambiguous_metadata {
                assert_eq!(metadata.unknown_fields.len(), 2);
                assert_eq!(metadata.reverse_video_track_order, None);
                assert!(
                    insta360_rs::telemetry::decode_exposure_record(&[0; 16], &metadata).is_err()
                );
            }
        }
    }
}

#[test]
fn rejects_oversized_iso_box_without_allocating_its_payload() {
    let mut data = Vec::new();
    data.extend_from_slice(&u32::MAX.to_be_bytes());
    data.extend_from_slice(b"ftyp");

    let mut reader = InsvReader::new(Cursor::new(data)).expect("reader");
    let error = reader.inspect().expect_err("invalid box must fail");

    assert!(error.to_string().contains("invalid ISO-BMFF box size"));
}

#[test]
fn record_payload_reads_are_indexed_and_size_bounded() {
    let fixture = x5_fixture();
    let mut reader = InsvReader::new(Cursor::new(fixture)).expect("reader");
    let gyro = reader
        .records()
        .expect("records")
        .into_iter()
        .find(|record| record.id == 3)
        .expect("gyro record");

    let error = reader
        .read_record_payload(&gyro, gyro.size - 1)
        .expect_err("limit must be honored");
    assert!(error.to_string().contains("read limit"));
    assert_eq!(
        reader
            .read_record_payload(&gyro, gyro.size)
            .expect("payload")
            .len(),
        40
    );
}

#[test]
fn typed_metadata_does_not_decode_an_unknown_record_encoding_as_protobuf() {
    let mut fixture = x5_fixture();
    let index_start = fixture.len() - 72 - 6 - 310;
    let mut reader = InsvReader::new(Cursor::new(&fixture)).unwrap();
    let metadata = reader
        .records()
        .unwrap()
        .into_iter()
        .find(|record| record.id == 1)
        .unwrap();
    fixture[(metadata.offset + metadata.size) as usize] = 99;
    fixture[index_start + 11] = 99;
    let mut reader = InsvReader::new(Cursor::new(fixture)).unwrap();
    assert_eq!(reader.records().unwrap()[0].format, 99);
    assert!(matches!(
        reader.metadata(),
        Err(insta360_rs::Error::MissingCapability(_))
    ));
}

#[test]
fn deterministic_mutations_reach_nested_boxes_indexes_and_metadata_without_panicking() {
    let baseline = x5_fixture();
    let mut state = 0xa409_3822_299f_31d0_u64;
    for iteration in 0..1024 {
        let mut bytes = baseline.clone();
        for _ in 0..1 + iteration % 5 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let offset = state as usize % bytes.len();
            bytes[offset] ^= (state >> 32) as u8;
        }
        let mut reader = InsvReader::new(Cursor::new(bytes)).unwrap();
        let _ = reader.inspect();
        let _ = reader.metadata();
        let _ = reader.records();
    }
}

#[test]
fn video_pts_expand_variable_durations_and_reorder_b_frames_without_reading_mdat() {
    let movie = timing_movie(
        &[(2, 30), (3, 60)],
        1_000,
        Some((1, &[(1, 0), (1, 60), (1, -30), (1, -60), (1, 0)])),
        None,
        5,
    );
    let (input, _) = sparse_movie(&[], &movie);
    #[cfg(target_os = "linux")]
    let before = bytes_read_by_test_thread();
    let timestamps = InsvReader::new(input)
        .unwrap()
        .video_presentation_timestamps()
        .unwrap();
    #[cfg(target_os = "linux")]
    assert!(bytes_read_by_test_thread() - before < 8192);
    assert_eq!(timestamps, [vec![0, 30_000, 60_000, 90_000, 180_000]]);
}

#[test]
fn video_pts_rescale_signed_and_unsigned_composition_offsets() {
    let signed = timing_movie(&[(3, 1_001)], 30_000, Some((1, &[(3, -1_001)])), None, 3);
    assert_eq!(read_timing(signed).unwrap(), [vec![-33_367, 0, 33_367]]);
    let unsigned = timing_movie(
        &[(1, 1)],
        1_000,
        Some((0, &[(1, i64::from(u32::MAX))])),
        None,
        1,
    );
    assert_eq!(read_timing(unsigned).unwrap(), [vec![4_294_967_295_000]]);
}

#[test]
fn video_pts_apply_simple_edit_origins_and_leading_empty_edits() {
    for version in [0, 1] {
        let trimmed = timing_movie(
            &[(8, 1_001)],
            30_000,
            None,
            Some((version, &[(100, 1_001, 1)])),
            8,
        );
        assert!(matches!(
            read_timing(trimmed),
            Err(insta360_rs::Error::MissingCapability(_))
        ));
        let delayed = timing_movie(
            &[(3, 1_001)],
            30_000,
            Some((0, &[(3, 2_002)])),
            Some((version, &[(40, -1, 1), (101, 2_002, 1)])),
            3,
        );
        assert_eq!(
            read_timing(delayed).unwrap(),
            [vec![40_000, 73_367, 106_733]]
        );
        let reordered_origin = timing_movie(
            &[(3, 1_001)],
            30_000,
            Some((0, &[(3, 2_002)])),
            Some((version, &[(101, 2_002, 1)])),
            3,
        );
        assert_eq!(
            read_timing(reordered_origin).unwrap(),
            [vec![0, 33_367, 66_733]]
        );
    }
}

#[test]
fn video_pts_reject_duplicate_movie_clocks_for_leading_edits() {
    let movie = timing_movie(
        &[(3, 30)],
        1_000,
        None,
        Some((0, &[(100, -1, 1), (300, 0, 1)])),
        3,
    );
    assert_eq!(
        read_timing(movie.clone()).unwrap(),
        [vec![100_000, 130_000, 160_000]]
    );
    let mut other = movie[8..40].to_vec();
    other[20..24].copy_from_slice(&2_000u32.to_be_bytes());
    let shifted = bmff_box(*b"moov", &[&other[..], &movie[40..]].concat());
    assert_eq!(
        read_timing(shifted).unwrap(),
        [vec![50_000, 80_000, 110_000]]
    );
    for headers in [[&other[..], &movie[8..40]], [&movie[8..40], &other[..]]] {
        let conflicting = bmff_box(*b"moov", &[headers[0], headers[1], &movie[40..]].concat());
        assert!(matches!(
            read_timing(conflicting),
            Err(insta360_rs::Error::InvalidMedia(reason)) if reason.contains("mvhd")
        ));
    }
}

#[test]
fn video_pts_reject_unsupported_edits_and_ambiguous_sample_tables() {
    for edits in [
        vec![(100, 0, 1), (100, 30, 1)],
        vec![(100, 0, 0)],
        vec![(100, 0, 2)],
        vec![(100, -2, 1)],
    ] {
        let fixture = timing_movie(&[(3, 30)], 1_000, None, Some((0, &edits)), 3);
        assert!(matches!(
            read_timing(fixture),
            Err(insta360_rs::Error::MissingCapability(_))
        ));
    }
    for fixture in [
        timing_movie(&[(3, 30)], 1_000, None, None, 4),
        timing_movie(&[(3, 0)], 1_000, None, None, 3),
        timing_movie(&[(0, 30)], 1_000, None, None, 3),
        timing_movie(&[(3, 30)], 0, None, None, 3),
        timing_movie(&[(3, 30)], 1_000, Some((1, &[(2, 0)])), None, 3),
        timing_movie(&[(3, 30)], 1_000, Some((1, &[(1, 30), (2, 0)])), None, 3),
        timing_movie(&[(3, 1)], 3_000_000, None, None, 3),
        timing_movie(&[(5_000_001, 30)], 1_000, None, None, 5_000_001),
    ] {
        assert!(read_timing(fixture).is_err());
    }
    let mut fragmented = timing_movie(&[(3, 30)], 1_000, None, None, 3);
    fragmented.extend_from_slice(&bmff_box(*b"moof", &[]));
    assert!(matches!(
        read_timing(fragmented),
        Err(insta360_rs::Error::MissingCapability(_))
    ));
}

fn read_timing(fixture: Vec<u8>) -> insta360_rs::Result<Vec<Vec<i64>>> {
    InsvReader::new(Cursor::new(fixture))?.video_presentation_timestamps()
}

// A large mdat backed by a file hole keeps the fixture small on disk.
fn sparse_movie(prefix: &[u8], suffix: &[u8]) -> (File, u64) {
    let mut file = tempfile::tempfile().unwrap();
    let box_size = 16_u32 * 1024 * 1024;
    file.write_all(prefix).unwrap();
    file.write_all(&box_size.to_be_bytes()).unwrap();
    file.write_all(b"mdat").unwrap();
    let end = file
        .seek(SeekFrom::Current(i64::from(box_size) - 8))
        .unwrap();
    file.write_all(suffix).unwrap();
    file.rewind().unwrap();
    (file, end)
}

#[cfg(target_os = "linux")]
fn bytes_read_by_test_thread() -> u64 {
    // Per-thread accounting excludes reads by other parallel Rust tests.
    std::fs::read_to_string("/proc/thread-self/io")
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix("rchar: "))
        .unwrap()
        .parse()
        .unwrap()
}

type CompositionRuns<'a> = (u8, &'a [(u32, i64)]);
type EditEntries<'a> = (u8, &'a [(u64, i64, i16)]);

fn timing_movie(
    durations: &[(u32, u32)],
    timescale: u32,
    composition: Option<CompositionRuns<'_>>,
    edits: Option<EditEntries<'_>>,
    sample_count: u32,
) -> Vec<u8> {
    let header = |scale: u32| {
        let mut payload = vec![0; 12];
        payload.extend_from_slice(&scale.to_be_bytes());
        payload.extend_from_slice(&[0; 8]);
        payload
    };
    let mut stts = vec![0; 4];
    stts.extend_from_slice(&(durations.len() as u32).to_be_bytes());
    for (count, delta) in durations {
        stts.extend_from_slice(&count.to_be_bytes());
        stts.extend_from_slice(&delta.to_be_bytes());
    }
    let mut stsz = vec![0; 4];
    stsz.extend_from_slice(&1_u32.to_be_bytes());
    stsz.extend_from_slice(&sample_count.to_be_bytes());
    let mut stbl = bmff_box(*b"stts", &stts);
    stbl.extend_from_slice(&bmff_box(*b"stsz", &stsz));
    if let Some((version, runs)) = composition {
        let mut ctts = vec![version, 0, 0, 0];
        ctts.extend_from_slice(&(runs.len() as u32).to_be_bytes());
        for (count, offset) in runs {
            ctts.extend_from_slice(&count.to_be_bytes());
            ctts.extend_from_slice(&(*offset as u32).to_be_bytes());
        }
        stbl.extend_from_slice(&bmff_box(*b"ctts", &ctts));
    }
    let mut mdia = bmff_box(*b"mdhd", &header(timescale));
    mdia.extend_from_slice(&bmff_box(*b"hdlr", b"\0\0\0\0\0\0\0\0vide"));
    mdia.extend_from_slice(&bmff_box(*b"minf", &bmff_box(*b"stbl", &stbl)));
    let mut trak = bmff_box(*b"mdia", &mdia);
    if let Some((version, entries)) = edits {
        let mut elst = vec![version, 0, 0, 0];
        elst.extend_from_slice(&(entries.len() as u32).to_be_bytes());
        for (duration, start, rate) in entries {
            if version == 1 {
                elst.extend_from_slice(&duration.to_be_bytes());
                elst.extend_from_slice(&start.to_be_bytes());
            } else {
                elst.extend_from_slice(&(*duration as u32).to_be_bytes());
                elst.extend_from_slice(&(*start as i32).to_be_bytes());
            }
            elst.extend_from_slice(&rate.to_be_bytes());
            elst.extend_from_slice(&[0; 2]);
        }
        trak.extend_from_slice(&bmff_box(*b"edts", &bmff_box(*b"elst", &elst)));
    }
    let mut moov = bmff_box(*b"mvhd", &header(1_000));
    moov.extend_from_slice(&bmff_box(*b"trak", &trak));
    bmff_box(*b"moov", &moov)
}

fn x5_fixture() -> Vec<u8> {
    x5_fixture_with_metadata(metadata_record())
}

fn parse_fixture_metadata(metadata: Vec<u8>) -> InsvMetadata {
    InsvReader::new(Cursor::new(x5_fixture_with_metadata(metadata)))
        .expect("reader")
        .metadata()
        .expect("metadata")
}

fn x5_fixture_with_metadata(metadata: Vec<u8>) -> Vec<u8> {
    let ftyp = bmff_box(*b"ftyp", b"isom\0\0\0\0isom");
    let track_a = video_track_box(300, 1_001);
    let track_b = video_track_box(300, 1_001);
    let mut moov_payload = track_a;
    moov_payload.extend_from_slice(&track_b);
    let moov = bmff_box(*b"moov", &moov_payload);

    let gyro = vec![0_u8; 40];
    let exposure = vec![0_u8; 32];
    let records = [(1_u8, 1_u8, metadata), (3, 0, gyro), (4, 0, exposure)];

    let mut payload = Vec::new();
    let mut index = vec![0_u8; 31 * 10];
    for (id, format, data) in records {
        let relative_offset = u32::try_from(payload.len()).expect("small fixture");
        let size = u32::try_from(data.len()).expect("small fixture");
        payload.extend_from_slice(&data);
        payload.push(format);
        payload.push(id);
        payload.extend_from_slice(&size.to_le_bytes());

        let entry = usize::from(id) * 10;
        index[entry] = id;
        index[entry + 1] = format;
        index[entry + 2..entry + 6].copy_from_slice(&size.to_le_bytes());
        index[entry + 6..entry + 10].copy_from_slice(&relative_offset.to_le_bytes());
    }
    let index_size = u32::try_from(index.len()).expect("small fixture");
    payload.extend_from_slice(&index);
    payload.extend_from_slice(&[0, 0]);
    payload.extend_from_slice(&index_size.to_le_bytes());
    payload.extend_from_slice(&[0; 32]);

    let extra_size = u32::try_from(payload.len() + 8 + MAGIC.len()).expect("small fixture");
    payload.extend_from_slice(&extra_size.to_le_bytes());
    payload.extend_from_slice(&3_u32.to_le_bytes());
    payload.extend_from_slice(MAGIC);

    let inst = bmff_box(*b"inst", &payload);
    let mut fixture = ftyp;
    fixture.extend_from_slice(&moov);
    fixture.extend_from_slice(&inst);
    fixture
}

fn video_track_box(sample_count: u32, sample_delta: u32) -> Vec<u8> {
    let mut mdhd = vec![0; 12];
    mdhd.extend_from_slice(&30_000_u32.to_be_bytes());
    mdhd.extend_from_slice(
        &sample_count
            .checked_mul(sample_delta)
            .expect("duration")
            .to_be_bytes(),
    );
    mdhd.extend_from_slice(&[0; 4]);

    let mut hdlr = vec![0; 8];
    hdlr.extend_from_slice(b"vide");
    hdlr.extend_from_slice(&[0; 12]);

    let mut sample_entry = vec![0; 36];
    sample_entry[0..4].copy_from_slice(&36_u32.to_be_bytes());
    sample_entry[4..8].copy_from_slice(b"hvc1");
    sample_entry[32..34].copy_from_slice(&2_880_u16.to_be_bytes());
    sample_entry[34..36].copy_from_slice(&2_880_u16.to_be_bytes());
    let mut stsd = vec![0; 4];
    stsd.extend_from_slice(&1_u32.to_be_bytes());
    stsd.extend_from_slice(&sample_entry);

    let mut stts = vec![0; 4];
    stts.extend_from_slice(&1_u32.to_be_bytes());
    stts.extend_from_slice(&sample_count.to_be_bytes());
    stts.extend_from_slice(&sample_delta.to_be_bytes());

    let mut stbl = bmff_box(*b"stsd", &stsd);
    stbl.extend_from_slice(&bmff_box(*b"stts", &stts));
    let minf = bmff_box(*b"minf", &bmff_box(*b"stbl", &stbl));

    let mut mdia = bmff_box(*b"mdhd", &mdhd);
    mdia.extend_from_slice(&bmff_box(*b"hdlr", &hdlr));
    mdia.extend_from_slice(&minf);
    bmff_box(*b"trak", &bmff_box(*b"mdia", &mdia))
}

fn metadata_record() -> Vec<u8> {
    let mut data = Vec::new();
    protobuf_bytes(&mut data, 1, b"TEST-X5-0001");
    protobuf_bytes(&mut data, 2, b"Insta360 X5");
    protobuf_bytes(&mut data, 3, b"v1.2.3_build4");
    protobuf_bytes(&mut data, 5, b"2_1.0_2.0_3.0");
    protobuf_varint(&mut data, 20, 30);
    protobuf_varint(&mut data, 24, 1_000_000);
    protobuf_fixed64(&mut data, 25, 12.5_f64.to_bits());
    let mut crop = Vec::new();
    protobuf_varint(&mut crop, 1, 5_888);
    protobuf_varint(&mut crop, 2, 2_944);
    protobuf_varint(&mut crop, 3, 5_760);
    protobuf_varint(&mut crop, 4, 2_880);
    protobuf_varint(
        &mut crop,
        5,
        u64::from(u32::from_ne_bytes((-64_i32).to_ne_bytes())),
    );
    protobuf_varint(&mut crop, 6, 32);
    protobuf_bytes(&mut crop, 7, b"future-crop-data");
    protobuf_bytes(&mut data, 27, &crop);
    protobuf_fixed64(&mut data, 28, 1.5_f64.to_bits());
    protobuf_varint(&mut data, 29, 1);
    protobuf_varint(&mut data, 30, 2_500);
    protobuf_bytes(&mut data, 53, b"2_2.0_3.0_4.0");
    protobuf_bytes(&mut data, 54, b"2_3.0_4.0_5.0");
    protobuf_varint(&mut data, 59, 0);
    protobuf_varint(&mut data, 62, 1);
    protobuf_varint(&mut data, 64, 2);
    let mut imu_range = Vec::new();
    protobuf_varint(&mut imu_range, 1, 32);
    protobuf_varint(&mut imu_range, 2, 2_000);
    protobuf_bytes(&mut data, 65, &imu_range);
    protobuf_varint(&mut data, 68, 6);
    protobuf_varint(&mut data, 79, 2);
    protobuf_varint(&mut data, 80, 1);
    protobuf_varint(&mut data, 104, 2);
    protobuf_bytes(&mut data, 111, b"2_6.0_7.0_8.0");
    protobuf_varint(&mut data, 127, 25);
    protobuf_varint(&mut data, 128, 183);
    protobuf_varint(&mut data, 129, 2);
    protobuf_varint(&mut data, 130, 1);
    protobuf_varint(&mut data, 131, 3);
    protobuf_varint(&mut data, 132, 2);
    protobuf_varint(&mut data, 133, 2_500);
    protobuf_varint(&mut data, 134, 1);
    protobuf_varint(&mut data, 135, 120_000_000);
    protobuf_varint(&mut data, 136, 4);

    let mut bare = Vec::new();
    protobuf_bytes(&mut bare, 1, b"bare");
    let mut water = Vec::new();
    protobuf_bytes(&mut water, 1, b"InvisibleDiveWater");
    let mut profile_group = Vec::new();
    protobuf_bytes(&mut profile_group, 1, &bare);
    protobuf_bytes(&mut profile_group, 1, &water);
    protobuf_bytes(&mut data, 145, &profile_group);
    protobuf_varint(&mut data, 186, 2);
    protobuf_varint(&mut data, 193, 1);
    protobuf_varint(&mut data, 300, 42);
    protobuf_fixed64(&mut data, 301, 0x0102_0304_0506_0708);
    protobuf_bytes(&mut data, 302, &[9, 8, 7]);
    protobuf_fixed32(&mut data, 303, 0xaabb_ccdd);
    data
}

fn protobuf_bytes(output: &mut Vec<u8>, field: u64, value: &[u8]) {
    encode_varint(output, field << 3 | 2);
    encode_varint(output, value.len() as u64);
    output.extend_from_slice(value);
}

fn protobuf_varint(output: &mut Vec<u8>, field: u64, value: u64) {
    encode_varint(output, field << 3);
    encode_varint(output, value);
}

fn protobuf_fixed64(output: &mut Vec<u8>, field: u64, value: u64) {
    encode_varint(output, (field << 3) | 1);
    output.extend_from_slice(&value.to_le_bytes());
}

fn protobuf_fixed32(output: &mut Vec<u8>, field: u64, value: u32) {
    encode_varint(output, (field << 3) | 5);
    output.extend_from_slice(&value.to_le_bytes());
}

fn encode_varint(output: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        output.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn bmff_box(kind: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = u32::try_from(payload.len() + 8).expect("small fixture");
    let mut output = Vec::with_capacity(size as usize);
    output.extend_from_slice(&size.to_be_bytes());
    output.extend_from_slice(&kind);
    output.extend_from_slice(payload);
    output
}

#[allow(dead_code)]
fn assert_inspection_is_send_sync(_: &InsvInspection) {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<InsvInspection>();
}

#[test]
fn studio_codec_codes_and_integer_interval_match_wire_values() {
    for (code, codec) in [
        (0, CodecType::Unknown),
        (1, CodecType::H264),
        (2, CodecType::H265),
        (3, CodecType::Mjpeg),
        (4, CodecType::H264Intra),
        (5, CodecType::H265Intra),
        (88, CodecType::Other(88)),
    ] {
        let mut data = Vec::new();
        protobuf_varint(&mut data, 132, code);
        assert_eq!(parse_fixture_metadata(data).codec_type, Some(codec));
    }
}

#[test]
fn timelapse_uses_only_the_descriptor_wire_type() {
    let mut bytes = Vec::new();
    protobuf_fixed32(&mut bytes, 30, 2.5_f32.to_bits());
    let malformed = parse_fixture_metadata(bytes);
    assert_eq!(malformed.timelapse_duration(), None);
    assert!(malformed
        .unknown_fields
        .iter()
        .any(|field| field.number == 30));
}

#[test]
fn integer_timelapse_interval_is_not_dropped() {
    let mut data = Vec::new();
    protobuf_varint(&mut data, 30, 10);
    let metadata = parse_fixture_metadata(data.clone());
    assert!(metadata.has_timelapse());
    assert_eq!(
        metadata.timelapse_duration(),
        Some(std::time::Duration::from_secs(10))
    );
    protobuf_varint(&mut data, 59, 1);
    assert_eq!(
        parse_fixture_metadata(data.clone()).timelapse_duration(),
        Some(std::time::Duration::from_millis(10))
    );
    protobuf_varint(&mut data, 133, 250);
    protobuf_varint(&mut data, 20, u64::MAX);
    let metadata = parse_fixture_metadata(data);
    assert_eq!(metadata.nominal_frame_rate, Some(-1));
    assert_eq!(
        metadata.timelapse_duration(),
        Some(std::time::Duration::from_millis(250))
    );
}

#[test]
fn ai_stitching_depends_on_projection_even_without_a_camera_profile() {
    let mut metadata = InsvMetadata::default();
    assert!(metadata.supports_ai_stitching());
    for name in insta360_rs::profile::camera_profiles()
        .iter()
        .flat_map(|profile| profile.aliases.iter().copied())
        .chain(
            insta360_rs::profile::camera_references()
                .iter()
                .map(|c| c.canonical_name),
        )
        .chain(["X6 Air", "X10", "Other X5 Camera"])
    {
        metadata.camera_name = Some(name.to_owned());
        assert!(metadata.supports_ai_stitching(), "{name}");
    }
}

#[cfg(feature = "media")]
#[test]
fn color_conversion_requires_a_matching_table_even_without_a_panorama_profile() {
    for (name, expected) in [
        (" insta360 x-5 ", Some("studio-i-log-x5-rec709")),
        ("Insta360 A3", Some("studio-i-log-x5-rec709")),
        ("ONE X5", Some("studio-i-log-x5-rec709")),
        ("Insta360 C9", Some("studio-i-log-x6-rec709")),
        ("X6", Some("studio-i-log-x6-rec709")),
        ("Insta360 AcePro2", Some("studio-i-log-ace-pro-2-rec709")),
        ("Luna", Some("studio-i-log-luna-rec709")),
        ("X4", None),
        ("X6 Air", None),
        ("Other X5 Camera", None),
        ("Ace Pro", None),
    ] {
        let metadata = InsvMetadata {
            camera_name: Some(name.to_owned()),
            ..Default::default()
        };
        assert_eq!(metadata.ilog_rec709_lut(), expected, "{name}");
    }
}

#[test]
fn supplemental_video_declarations_keep_order_without_changing_projection() {
    use insta360_rs::container::{
        CaptureDetail as D, EvoStatusMode, FrameRate, StitchRecommendation, VideoBitDepth,
        VideoColorSpace,
    };
    let mut data = Vec::new();
    let mut rate = Vec::new();
    protobuf_varint(&mut rate, 1, 30000);
    protobuf_varint(&mut rate, 2, 1001);
    for tag in [78, 195, 196] {
        protobuf_bytes(&mut data, tag, &rate);
    }
    for (tag, value) in [
        (32, 1),
        (154, 3),
        (155, 100),
        (157, 1),
        (203, 2),
        (204, 1),
        (205, 1),
        (215, 1),
        (136, 5),
        (68, 13),
        (186, 21),
    ] {
        protobuf_varint(&mut data, tag, value);
    }
    protobuf_bytes(&mut data, 187, b"accessory");
    protobuf_bytes(&mut data, 197, b"v8");
    let mut calib = Vec::new();
    protobuf_bytes(&mut calib, 9, b"dual");
    protobuf_bytes(&mut data, 192, &calib);
    for version in [8, 9] {
        let mut offset = Vec::new();
        protobuf_varint(&mut offset, 1, version);
        protobuf_bytes(&mut offset, 2, b"preserve");
        protobuf_bytes(&mut data, 206, &offset);
    }
    let mut params = Vec::new();
    protobuf_bytes(&mut params, 7, b"custom");
    protobuf_varint(&mut params, 8, 2);
    protobuf_varint(&mut params, 9, 77);
    protobuf_bytes(&mut data, 212, &params);
    let mut crop = Vec::new();
    protobuf_fixed32(&mut crop, 3, (-0.25_f32).to_bits());
    protobuf_varint(&mut crop, 5, 1);
    protobuf_bytes(&mut data, 222, &crop);
    let metadata = parse_fixture_metadata(data);
    assert!(metadata.offsets.is_empty());
    assert!(metadata.is_evo_180());
    assert_eq!(
        metadata.capture_offset_version,
        Some(CaptureOffsetVersion::V8)
    );
    assert_eq!(metadata.offset_state, Some(OffsetState::FilterJoystick));
    assert_eq!(
        metadata.lens_accessory_type,
        Some(LensAccessoryType::DivingHousing)
    );
    assert_eq!(metadata.recorded_color_mode, Some(RecordedColorMode::ILog));
    let rate = FrameRate {
        num: 30000,
        den: 1001,
    };
    let details = metadata.capture_details();
    assert_eq!(
        &details[..13],
        &[
            D::FrameRate(rate),
            D::OriginFrameRate(rate),
            D::FinalFrameRate(rate),
            D::EvoStatusMode(EvoStatusMode::Degrees180),
            D::TrimStart(3),
            D::TrimEnd(100),
            D::RecommendedStitch(StitchRecommendation::Ai2),
            D::MainVideoBitDepth(VideoBitDepth::Bits10),
            D::OptionalVideoBitDepth(VideoBitDepth::Bits8),
            D::VideoColorSpace(VideoColorSpace::Bt709),
            D::IsVfrRecord(true),
            D::LensAccessoryOffset("accessory".into()),
            D::OffsetV8("v8".into())
        ]
    );
    assert!(
        matches!(&details[13..],[D::OffsetCalibration(c),D::OffsetInfo{version:8,..},D::OffsetInfo{version:9,..}, D::ShootingLut(lut),D::EisCrop(crop)] if c.v7_dual_refined.as_deref()==Some("dual") && lut.level==Some(77) && crop.shift_x==Some(-0.25))
    );
}

#[test]
fn tag_212_shooting_controls_survive_without_a_lut_or_color_mode() {
    use insta360_rs::container::CaptureDetail;
    let parameters = [8, 0, 16, 4, 24, 3, 32, 1, 40, 4, 48, 99];
    let mut data = Vec::new();
    protobuf_bytes(&mut data, 212, &parameters);
    protobuf_bytes(&mut data, 212, &[0x12, 0]);
    let metadata = parse_fixture_metadata(data);
    assert_eq!(metadata.recorded_color_mode, None);
    assert_eq!(metadata.unknown_fields.len(), 2);
    let details = metadata.capture_details();
    let [CaptureDetail::ShootingLut(params)] = details.as_slice() else {
        panic!("the malformed message must remain opaque");
    };
    assert_eq!(params.contrast_level, Some(0));
    assert_eq!(params.saturation_level, Some(4));
    assert_eq!(
        params.sharpness_level.unwrap().name,
        Some("SHARPNESS_LEVEL_HIGH")
    );
    assert_eq!(
        params.metering_mode.unwrap().name,
        Some("METERING_MODE_AVERAGE")
    );
    assert_eq!(
        params.focus_mode.unwrap().name,
        Some("FOCUS_MODE_CAF_VIDEO")
    );
    assert_eq!(params.fovc_flag.unwrap().code, 99);
    assert_eq!(params.fovc_flag.unwrap().name, None);
    assert_eq!(params.lut_type, None);
}

#[test]
fn malformed_declarations_remain_archivable() {
    let mut data = Vec::new();
    protobuf_bytes(&mut data, 78, &[8, 30, 16, 0]);
    protobuf_bytes(&mut data, 206, &[8, 8]);
    protobuf_bytes(&mut data, 197, &[0xff]);
    let mut crop = Vec::new();
    protobuf_fixed32(&mut crop, 1, f32::NAN.to_bits());
    protobuf_bytes(&mut data, 222, &crop);
    let metadata = parse_fixture_metadata(data);
    assert!(metadata.capture_details().is_empty());
    assert_eq!(metadata.unknown_fields.len(), 4);
}

#[test]
fn record_types_follow_the_studio_descriptor() {
    use insta360_rs::container::{record_type_name, RecordInfo};
    let schema: serde_json::Value =
        serde_json::from_str(include_str!("../docs/insv-evidence/extra-info.json")).unwrap();
    for id in 1..=u8::MAX {
        assert_eq!(
            record_type_name(id),
            schema["ExtraType"][id.to_string()].as_str()
        );
        let record = RecordInfo {
            id,
            format: 0,
            offset: 0,
            size: 0,
        };
        assert_eq!(
            record.is_image_record(),
            matches!(
                record_type_name(id),
                Some(
                    "EXTRA_TYPE_THUMBNAIL"
                        | "EXTRA_TYPE_EXT_THUMBNAIL"
                        | "EXTRA_TYPE_SHELL_RECOGNITION_DATA"
                        | "EXTRA_TYPE_THUMBNAIL_SMALL"
                )
            )
        );
    }
    assert_ne!(record_type_name(57), record_type_name(61));
    let mut data = Vec::new();
    protobuf_varint(&mut data, 221, 4);
    assert!(
        matches!(&parse_fixture_metadata(data).capture_details()[..],
        [insta360_rs::container::CaptureDetail::SmallThumbnailType(c)] if c.name==Some("THUMBNAIL_TYPE_H265"))
    );
}

fn v2_fixture(json: &[u8], gyro: Option<&[u8]>) -> Vec<u8> {
    let mut bytes = bmff_box(*b"ftyp", b"isom\0\0\0\0isom");
    bytes.extend(bmff_box(*b"mdat", &[0; 48]));
    if let Some(gyro) = gyro {
        bytes.extend(gyro);
        bytes.extend((gyro.len() as u32).to_le_bytes());
        bytes.extend([0x44; 8]);
        bytes.extend(b"9c792b1ac55c40418d36ffb0d1d16b58");
    }
    bytes.extend(json);
    bytes.extend((json.len() as u32).to_le_bytes());
    bytes.extend(2_u32.to_le_bytes());
    bytes.extend(MAGIC);
    bytes
}

#[test]
fn v2_regions_are_separate_from_v3_records_and_render_metadata() {
    let json = br#"{"camera":"Nano","offset":"2_3","future":[true,1]}"#;
    for gyro in [None, Some(&[0x0a, 2, 0x20, 1][..]), Some(&[][..])] {
        let bytes = v2_fixture(json, gyro);
        let mut reader = InsvReader::new(Cursor::new(&bytes)).unwrap();
        let inspection = reader.inspect().unwrap();
        assert_eq!(inspection.trailer.version, 2);
        assert_eq!(inspection.trailer.offset, 76);
        assert_eq!(inspection.trailer.size, bytes.len() as u64 - 76);
        assert_eq!(inspection.trailer.record_count, 0);
        assert!(inspection.records.is_empty());
        assert!(reader.records().unwrap().is_empty());
        assert_eq!(reader.metadata().unwrap(), inspection.metadata);
        assert!(!inspection.supports_realtime_clock());
        assert!(inspection.metadata.offsets.is_empty());
        assert_eq!(
            inspection.metadata.json_metadata.unwrap()["future"],
            serde_json::json!([true, 1])
        );
        assert_eq!(
            inspection.metadata.v2_gyro.map(|g| (g.offset, g.size)),
            gyro.map(|g| (76, g.len() as u64))
        );
    }
}

#[test]
fn damaged_v2_boundaries_and_json_cannot_become_typed_metadata() {
    for index in [76 + 4, 76 + 4 + 44 + 2] {
        let mut bytes = v2_fixture(b"{}", Some(b"gyro"));
        bytes[index..index + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(InsvReader::new(Cursor::new(bytes))
            .unwrap()
            .inspect()
            .is_err());
    }
    let mut bytes = v2_fixture(b"{}", None);
    bytes[20..24].copy_from_slice(&0_u32.to_be_bytes());
    assert!(InsvReader::new(Cursor::new(bytes))
        .unwrap()
        .inspect()
        .is_err());
    let mut bytes = x5_fixture();
    let version = bytes.len() - 36;
    bytes[version..version + 4].copy_from_slice(&2_u32.to_le_bytes());
    assert!(matches!(
        InsvReader::new(Cursor::new(bytes)).unwrap().records(),
        Err(insta360_rs::Error::InvalidMedia(_))
    ));
    for invalid in [&b"{"[..], &[0xff], &[]] {
        let mut reader = InsvReader::new(Cursor::new(v2_fixture(invalid, None))).unwrap();
        assert!(reader.trailer_info().is_ok());
        assert!(reader.metadata().is_err());
    }
}

#[test]
fn v3_json_stays_inspectable_without_assuming_protobuf_keys() {
    let mut region = br#"{"camera":"Nano"}"#.to_vec();
    let len = region.len() as u32;
    region.extend([2, 1]);
    region.extend(len.to_le_bytes());
    let mut reader = InsvReader::new(Cursor::new(fixture_with_record_region(region))).unwrap();
    let result = reader.inspect().unwrap();
    assert_eq!(result.trailer.version, 3);
    assert_eq!(result.metadata.json_metadata.unwrap()["camera"], "Nano");
    assert_eq!(result.metadata.camera_name, None);
}

#[test]
fn repeated_optical_profiles_survive_reordering_and_unknown_groups() {
    let mut scalar = Vec::new();
    protobuf_bytes(&mut scalar, 1, b"bare");
    protobuf_fixed64(&mut scalar, 2, 200f64.to_bits());
    let mut transform = Vec::new();
    protobuf_bytes(&mut transform, 1, b"bare");
    for v in [0f64, 1., 2., 3., 4., 5.] {
        protobuf_fixed64(&mut transform, 2, v.to_bits());
    }
    let mut future = Vec::new();
    protobuf_bytes(&mut future, 1, b"future");
    let mut raw = Vec::new();
    protobuf_bytes(&mut raw, 2, &scalar);
    protobuf_bytes(&mut raw, 1, &transform);
    protobuf_bytes(&mut raw, 2, &scalar);
    protobuf_bytes(&mut raw, 7, &future);
    protobuf_bytes(&mut raw, 7, &[0xff]);
    let mut data = Vec::new();
    protobuf_bytes(&mut data, 145, &raw);
    protobuf_bytes(&mut data, 145, &[0x80]);
    protobuf_bytes(&mut data, 145, &raw);
    let metadata = parse_fixture_metadata(data);
    assert_eq!(
        metadata.profile_extensions,
        vec![raw.clone(), vec![0x80], raw]
    );
    assert_eq!(metadata.profiles.len(), 1);
    assert_eq!(metadata.profiles[0].payload, transform);
    let entries: Vec<_> = metadata.profile_entries().collect();
    assert_eq!(entries.len(), 10);
    assert_eq!(entries[0].scalar, Some(200.));
    assert_eq!(entries[0].payload, scalar);
    assert_eq!(entries[0], entries[2]);
    assert_eq!(entries[1].scalar, None);
    assert_eq!(entries[3].name, Some("future"));
    assert_eq!(entries[4].name, None);
    assert_eq!(entries[5].extension_index, 2);
}

#[test]
fn retiming_evidence_never_synthesizes_a_camera_clock() {
    let inspect = |bytes| {
        InsvReader::new(Cursor::new(x5_fixture_with_metadata(bytes)))
            .unwrap()
            .inspect()
            .unwrap()
    };
    let mut group = Vec::new();
    protobuf_bytes(&mut group, 26, &[8, 17]);
    assert!(!inspect(group).supports_realtime_clock());
    let mut rates = Vec::new();
    protobuf_bytes(&mut rates, 195, &[8, 120, 16, 4]);
    protobuf_bytes(&mut rates, 196, &[8, 30, 16, 1]);
    assert!(inspect(rates.clone()).supports_realtime_clock());
    for (tag, value) in [(73, 1), (215, 1)] {
        let mut encoded = rates.clone();
        protobuf_varint(&mut encoded, tag, value);
        assert!(!inspect(encoded).supports_realtime_clock());
    }
    for rate in [
        &[8, 120, 16, 1][..],
        &[8, 60, 8, 30, 16, 1],
        &[8, 30, 16, 0],
        &[0xff],
    ] {
        let mut encoded = rates.clone();
        protobuf_bytes(&mut encoded, 195, rate);
        let inspected = inspect(encoded);
        assert!(!inspected.supports_realtime_clock());
        assert_eq!(inspected.metadata.unknown_fields.len(), 3);
    }
}

#[test]
fn capture_enum_names_follow_studio_even_for_modes_outside_the_recording_corpus() {
    let schema: serde_json::Value =
        serde_json::from_str(include_str!("../docs/insv-evidence/extra-info.json")).unwrap();
    let mut bytes = Vec::new();
    let mut expected = Vec::new();
    for tag in [
        18, 46, 47, 51, 57, 61, 73, 74, 75, 81, 97, 105, 106, 107, 118, 119, 123, 124, 126, 149,
        150, 151, 152, 156, 161, 163, 164, 188, 199, 221,
    ] {
        let declaration = schema["ExtraMetadata"][tag.to_string()].as_str().unwrap();
        let (_, kind) = declaration.split_once(" enum ").unwrap();
        for (number, name) in schema["enums"][kind].as_object().unwrap() {
            let code = number.parse::<u64>().unwrap();
            protobuf_varint(&mut bytes, tag, code);
            expected.push(serde_json::json!({"code": code, "name": name}));
        }
        protobuf_varint(&mut bytes, tag, 1024);
        expected.push(serde_json::json!({"code": 1024, "name": null}));
    }
    let actual = parse_fixture_metadata(bytes).capture_details();
    assert_eq!(actual.len(), expected.len());
    for (detail, reference) in actual.iter().zip(expected) {
        let value = serde_json::to_value(detail).unwrap();
        assert_eq!(
            value.as_object().unwrap().values().next().unwrap(),
            &reference
        );
    }
}

#[test]
fn capture_scalars_and_repeated_audio_tracks_preserve_wire_order() {
    use insta360_rs::container::CaptureDetail as D;

    let mut bytes = Vec::new();
    for (tag, value) in [(172, 7), (176, 1), (180, 0), (184, 1), (185, u64::MAX)] {
        protobuf_varint(&mut bytes, tag, value);
    }
    let mut audio = Vec::new();
    protobuf_varint(&mut audio, 1, u64::MAX);
    protobuf_varint(&mut audio, 2, 384);
    protobuf_bytes(&mut bytes, 121, &audio);
    protobuf_bytes(&mut bytes, 121, &[24, 3, 32, 2]);
    protobuf_bytes(&mut bytes, 121, &[0xff]);
    protobuf_bytes(&mut bytes, 109, &[8, 1]);
    protobuf_bytes(&mut bytes, 213, &[10, 2, 8, 0]);
    let metadata = parse_fixture_metadata(bytes);
    assert_eq!(metadata.unknown_fields.len(), 10);
    let details = metadata.capture_details();
    let [D::PreRecFranoSec(7), D::IsAfLens(true), D::BeautyModeOn(false), D::BeautySupported(true), D::RecordStartTimestampMs(-1), D::AudioTrack(first), D::AudioTrack(second)] =
        details.as_slice()
    else {
        panic!("unexpected capture declarations");
    };
    assert_eq!((first.volume, first.delay_time), (Some(-1), Some(384)));
    assert_eq!(
        second.channel_mode.unwrap().name,
        Some("AUDIO_CHANNEL_MODE_STEREO")
    );
    assert_eq!(
        second.focus_mode.unwrap().name,
        Some("AUDIO_FOCUS_MODE_FORWARD")
    );
}
