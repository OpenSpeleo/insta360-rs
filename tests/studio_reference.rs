//! Independent numerical references from scripts/reference/studio_motion.py.
//! The intermediate gravity vector points down. Only qualified captures have
//! independent evidence for the final projector mounting used below.

use std::collections::BTreeSet;
use std::time::Duration;

use insta360_rs::container::{
    CropWindow, EmbeddedOffset, FileCategory, FileRotation, ImuRange, InsvMetadata,
    PanoRecordTrackOrder, PanoRecordType, StreamType, VideoPtsMapType,
};
use insta360_rs::motion::profile::CameraMotionProfile;
use insta360_rs::motion::studio::StudioGyro;
use insta360_rs::profile::camera_profiles;
use insta360_rs::{CalibrationResolver, MotionSample};
use serde::Deserialize;

#[test]
fn studio_references_share_one_worker_and_arm64_slice() {
    #[derive(Debug, Deserialize, PartialEq)]
    struct Source {
        worker_sha256: String,
        arm64_sha256: String,
    }

    let source: Source =
        serde_json::from_str(include_str!("studio_reference/motion.json")).unwrap();
    for digest in [&source.worker_sha256, &source.arm64_sha256] {
        assert_eq!(digest.len(), 64);
        assert!(digest.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }
    for capture in [
        include_str!("studio_reference/offsets.json"),
        include_str!("studio_reference/filters.json"),
        include_str!("studio_reference/poses.json"),
        include_str!("studio_reference/readout.json"),
        include_str!("studio_projection/cases.json"),
    ] {
        assert_eq!(serde_json::from_str::<Source>(capture).unwrap(), source);
    }
}

#[derive(Deserialize)]
struct References {
    lens_configs: Vec<Config>,
    axes: Vec<Axes>,
}

#[derive(Deserialize)]
struct Config {
    family: String,
    lens_ids: Vec<u32>,
    accepted: Vec<Selection>,
    all_versions_gyro_type: Option<u32>,
}

#[derive(Deserialize)]
struct Selection {
    word: u32,
    version: u32,
    gyro_type: u32,
}

#[derive(Deserialize)]
struct Axes {
    gyro_type: u32,
    acceleration: [f64; 3],
    angular_velocity: [f64; 3],
    aligned_gravity: [f64; 3],
    aligned_rate: [f64; 3],
}

fn references() -> References {
    serde_json::from_str(include_str!("studio_reference/motion.json")).unwrap()
}

fn v6(lens: u32, word: u32) -> EmbeddedOffset {
    let mut fields = vec!["2".to_string()];
    for x in [32, 96] {
        fields.extend([1, 26, 26, x, 32].map(|v| v.to_string()));
        // Three angles, three translations and thirteen distortion coefficients.
        fields.extend((0..19).map(|_| "0".to_string()));
        fields.extend([128, 64, lens].map(|v| v.to_string()));
    }
    fields.push(word.to_string());
    EmbeddedOffset {
        version: 6,
        original: false,
        value: fields.join("_"),
    }
}

fn metadata(family: &str) -> InsvMetadata {
    let mut metadata = InsvMetadata {
        camera_name: Some(format!("Insta360 {family}")),
        is_raw_gyro: Some(true),
        imu_range: Some(ImuRange {
            accelerometer_g: 32.0,
            gyroscope_degrees_per_second: 2000.0,
        }),
        ..Default::default()
    };
    if family == "X6" {
        metadata.firmware = Some("v1.2.36".into());
        metadata.reverse_video_track_order = Some(true);
        metadata.video_pts_map_type = Some(VideoPtsMapType::ReadingInExposureFile);
        metadata.file_rotation = Some(FileRotation::Degrees0);
        metadata.file_category = Some(FileCategory::DoubleFisheyePanorama);
        metadata.stream_type = Some(StreamType::DualStreamTracksReversed);
        metadata.pano_record_type = Some(PanoRecordType::MultiTrack);
        metadata.pano_record_track_order = Some(PanoRecordTrackOrder::Track0IsStream10);
        metadata.crop_window = Some(CropWindow {
            source_width: 7744,
            source_height: 7744,
            destination_width: 7680,
            destination_height: 7680,
            x_offset: 0,
            y_offset: 0,
            unknown_fields: vec![],
        });
    }
    metadata
}

#[test]
fn air_suppliers_keep_source_version_without_enabling_an_unverified_projector() {
    let mut metadata = metadata("X4 Air");
    let resolver = CalibrationResolver::default();
    let air = references()
        .lens_configs
        .into_iter()
        .find(|row| row.family == "X4 Air")
        .unwrap();
    for lens in [131, 142] {
        assert!(air.lens_ids.contains(&lens));
        for version in &air.accepted {
            let offset = v6(lens, version.word);
            let calibration = resolver
                .resolve_embedded_offset(&offset, &Default::default())
                .unwrap();
            assert_eq!(calibration.offset_version, 6);
            assert_eq!(calibration.offset_flags >> 8, version.version);
            assert_eq!(calibration.lenses.map(|lens| lens.lens_type), [lens; 2]);
            metadata.offsets = vec![offset];
            for alias in ["Insta360 X4 Air", "X4AIR", "B2", "Insta360 B2"] {
                metadata.camera_name = Some(alias.to_string());
                assert!(CameraMotionProfile::from_metadata(&metadata).is_err());
            }
        }
    }
}

#[test]
fn studio_lens_matrix_covers_the_sdk_registry() {
    let registered: BTreeSet<_> = camera_profiles()
        .iter()
        .flat_map(|camera| {
            camera
                .lenses
                .iter()
                .map(|lens| (camera.canonical_name.to_string(), lens.lens_id))
        })
        .collect();
    let observed: BTreeSet<_> = references()
        .lens_configs
        .into_iter()
        .flat_map(|row| {
            row.lens_ids
                .into_iter()
                .map(move |lens| (format!("Insta360 {}", row.family), lens))
        })
        .collect();
    assert_eq!(observed, registered);
}

#[test]
fn raw_profiles_accept_only_studio_variants_with_a_qualified_mounting() {
    let refs = references();
    for config in refs.lens_configs {
        let mut metadata = metadata(&config.family);
        for lens in config.lens_ids {
            for version in 0..=255 {
                let gyro_type = config
                    .accepted
                    .iter()
                    .find(|s| s.version == version)
                    .map(|s| s.gyro_type)
                    .or(config.all_versions_gyro_type);
                let model = &metadata.camera_profile().unwrap().camera;
                let studio = StudioGyro::from_lens(model, lens, version as u8);
                assert_eq!(
                    studio.as_ref().ok().map(|g| u32::from(g.gyro_type())),
                    gyro_type
                );
                if let Ok(gyro) = studio {
                    let mut total = 0;
                    for axes in refs
                        .axes
                        .iter()
                        .filter(|a| a.gyro_type == u32::from(gyro.gyro_type()))
                    {
                        let aligned = gyro
                            .align(axes.acceleration, axes.angular_velocity)
                            .unwrap();
                        assert_eq!(aligned.gravity, axes.aligned_gravity);
                        assert_eq!(aligned.angular_velocity, axes.aligned_rate);
                        total += 1;
                    }
                    assert_eq!(total, 4);
                }
                let word = (6 << 16) | (version << 8);
                metadata.offsets = vec![v6(lens, word)];
                let profile = CameraMotionProfile::from_metadata(&metadata);
                let qualified =
                    matches!(config.family.as_str(), "X4" | "X5" | "X6") && gyro_type == Some(145);
                assert_eq!(
                    profile.is_ok(),
                    qualified,
                    "{} lens {lens} version {version} returned {profile:?}",
                    config.family
                );
                if let Ok(profile) = profile {
                    let gyro = gyro_type.unwrap();
                    let mut total = 0;
                    for axes in refs.axes.iter().filter(|a| a.gyro_type == gyro) {
                        let raw = MotionSample::new(
                            Duration::from_millis(15),
                            axes.acceleration,
                            axes.angular_velocity,
                        )
                        .unwrap();
                        let sample = profile.normalize_sample(raw).unwrap();
                        // The measured type 145 mounting is a half-turn around Y.
                        // Specific force has opposite polarity to gravity.
                        let [gx, gy, gz] = axes.aligned_gravity;
                        let [wx, wy, wz] = axes.aligned_rate;
                        assert_eq!(sample.acceleration, [gx, -gy, gz]);
                        assert_eq!(sample.angular_velocity, [-wx, wy, -wz]);
                        total += 1;
                    }
                    assert_eq!(total, 4);
                }
            }
        }
    }
}

fn v1(word: u32) -> EmbeddedOffset {
    EmbeddedOffset {
        version: 1,
        original: false,
        value: format!("2_26_32_32_0_0_0_26_96_32_0_0_0_128_64_{word}"),
    }
}

#[test]
fn dual_v1_lens_and_version_match_the_worker() {
    #[derive(Deserialize)]
    struct Offsets {
        dual_v1: Vec<Word>,
    }
    #[derive(Deserialize)]
    struct Word {
        word: u32,
        lens_ids: [u32; 2],
        version: u32,
    }
    let offsets: Offsets =
        serde_json::from_str(include_str!("studio_reference/offsets.json")).unwrap();
    let resolver = CalibrationResolver::default();
    for vector in offsets.dual_v1 {
        let mut data = metadata(match vector.lens_ids[0] {
            71 => "X4",
            113 => "X5",
            131 | 142 => "X4 Air",
            other => panic!("unknown reference lens {other}"),
        });
        data.offsets = vec![v1(vector.word)];
        let parsed = resolver
            .resolve_metadata(
                &data,
                &Default::default(),
                insta360_rs::calibration::OffsetSource::Current,
            )
            .unwrap();
        assert_eq!(parsed.lenses.map(|l| l.lens_type), vector.lens_ids);
        assert_eq!(parsed.offset_flags >> 8, vector.version);
    }
    assert!(resolver
        .resolve_embedded_offset(&v1(0x60471), &Default::default())
        .is_err());
}

#[test]
fn current_primary_selects_gyro_before_secondary_and_never_uses_originals() {
    let mut data = metadata("X5");
    let primary = v1(113);
    let secondary = v6(113, 0x60400);
    for offsets in [
        vec![primary.clone(), secondary.clone()],
        vec![secondary.clone(), primary.clone()],
    ] {
        data.offsets = offsets;
        assert_eq!(StudioGyro::from_metadata(&data).unwrap().gyro_type(), 147);
        assert!(CameraMotionProfile::from_metadata(&data).is_err());
    }
    data.offsets = vec![secondary.clone()];
    assert_eq!(StudioGyro::from_metadata(&data).unwrap().gyro_type(), 145);
    data.ambiguous_metadata = true;
    assert!(StudioGyro::from_metadata(&data).is_err());
    assert!(CameraMotionProfile::from_metadata(&data).is_err());
    data.ambiguous_metadata = false;
    data.file_category = Some(FileCategory::Plane);
    assert!(StudioGyro::from_metadata(&data).is_err());
    assert!(CameraMotionProfile::from_metadata(&data).is_err());
    data.file_category = None;
    data.offsets.push(v1(0x271));
    assert!(StudioGyro::from_metadata(&data).is_err());
    data.offsets = vec![v1(0x471), primary];
    assert!(StudioGyro::from_metadata(&data).is_err());
    data.offsets = vec![EmbeddedOffset {
        original: true,
        ..secondary
    }];
    assert!(StudioGyro::from_metadata(&data).is_err());
    assert!(CameraMotionProfile::from_metadata(&data).is_err());
}
