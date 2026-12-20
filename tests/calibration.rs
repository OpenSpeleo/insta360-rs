use insta360_rs::{Environment, Housing, LensAccessory, MountingAccessory};

use insta360_rs::calibration::{
    metashape::fit_metashape, CalibrationCandidate, EmbeddedProfilePayload, LensProjectionModel,
    OffsetSource, ParsedEmbeddedProfile,
};
use insta360_rs::container::{
    EmbeddedOffset, EmbeddedProfile, GuardDetectedType, InsvMetadata, LensAccessoryType,
    OffsetState,
};
use insta360_rs::{CalibrationPolicy, CalibrationResolver, CameraModel, Error, OpticalConfig};

const FLAGS: u32 = 0x400;

fn v1_offset(radius: f64, lens_type: u32) -> String {
    let lens = |cx: f64, rotation_z: f64| vec![radius, cx, 50.0, 0.0, 0.0, rotation_z];
    let mut fields = vec!["2".to_owned()];
    fields.extend(lens(50.0, 0.0).into_iter().map(number));
    fields.extend(lens(150.0, 180.0).into_iter().map(number));
    fields.extend([
        "200".to_owned(),
        "100".to_owned(),
        (FLAGS | lens_type).to_string(),
    ]);
    fields.join("_")
}

fn v2_offset(radius: f64, lens_type: u32) -> String {
    let lens = |cx: f64, rotation_z: f64| {
        vec![
            radius,
            cx,
            50.0,
            0.0,
            0.0,
            rotation_z,
            0.0,
            0.0,
            0.0,
            1.0,
            -0.1,
            0.01,
            -0.001,
            200.0,
            100.0,
            f64::from(lens_type),
        ]
    };
    encode_records(2, &[lens(50.0, 0.0), lens(150.0, 180.0)])
}

fn v3_offset(focal: f64, lens_type: u32) -> String {
    let lens = |cx: f64, rotation_z: f64| {
        vec![
            2.0,
            focal,
            focal + 0.5,
            cx,
            50.0,
            0.0,
            0.0,
            rotation_z,
            0.0,
            0.0,
            0.0,
            0.1,
            -0.01,
            0.001,
            -0.0001,
            0.00001,
            200.0,
            100.0,
            f64::from(lens_type),
        ]
    };
    encode_records(3, &[lens(50.0, 0.0), lens(150.0, 180.0)])
}

fn v6_offset(focal: f64, lens_type: u32) -> String {
    let lens = |cx: f64, rotation_z: f64| {
        let mut values = vec![
            2.0,
            focal,
            focal + 0.5,
            cx,
            50.0,
            0.0,
            0.0,
            rotation_z,
            0.0,
            0.0,
            0.0,
        ];
        values.extend((1..=13).map(|value| f64::from(value) / 100.0));
        values.extend([200.0, 100.0, f64::from(lens_type)]);
        values
    };
    encode_records(6, &[lens(50.0, 0.0), lens(150.0, 180.0)])
}

fn encode_records(version: u8, records: &[Vec<f64>]) -> String {
    let mut fields = vec![records.len().to_string()];
    for record in records {
        fields.extend(record.iter().copied().map(number));
    }
    fields.push(((u32::from(version) << 16) | FLAGS).to_string());
    fields.join("_")
}

fn number(value: f64) -> String {
    value.to_string()
}

fn offset(version: u8, original: bool, value: String) -> EmbeddedOffset {
    EmbeddedOffset {
        version,
        original,
        value,
    }
}

#[test]
fn asymmetric_offset_angles_project_body_rays_in_both_slots() {
    // Studio ARM64 OffsetParser + MultiFlowstateSystem, with independent angles
    // per record. Studio +Y and -Z correspond to projector +Y and +Z.
    let angles = [[1.25, -0.75, 89.375], [2.375, 0.3125, 90.875]];
    let expected = [
        [
            [
                -0.9998517228872827,
                -0.01090549566379706,
                -0.013326755181244987,
            ],
            [
                -0.011192688005378648,
                0.9997025462382585,
                0.021668935828935476,
            ],
        ],
        [
            [
                0.9998650672643012,
                -0.015257919627752248,
                -0.006086308666765072,
            ],
            [
                0.015496801233998936,
                0.9990244977664529,
                0.04135096146403572,
            ],
        ],
    ];
    for (version, offset, stride, first) in [
        (1, v1_offset(40., 113), 6, 4),
        (2, v2_offset(40., 113), 16, 4),
        (3, v3_offset(55., 113), 19, 6),
        (6, v6_offset(55., 113), 27, 6),
    ] {
        let mut fields: Vec<_> = offset.split('_').map(str::to_owned).collect();
        for (index, triple) in angles.iter().enumerate() {
            let start = first + index * stride;
            fields[start..start + 3].clone_from_slice(&triple.map(number));
        }
        let calibration = CalibrationResolver::default()
            .resolve(
                &[CalibrationCandidate::new(version, None, fields.join("_"))],
                &OpticalConfig::new(Housing::None, Environment::Air),
            )
            .unwrap();
        for (slot, lens) in calibration.lenses.iter().enumerate() {
            assert_eq!(lens.euler_degrees, angles[slot]);
            for (ray, want) in [[0., 1., 0.], [0., 0., 1.]].into_iter().zip(expected[slot]) {
                let actual = lens.orientation.rotate_vector(ray);
                assert!(
                    actual
                        .into_iter()
                        .zip(want)
                        .all(|(a, b)| (a - b).abs() < 1e-12),
                    "V{version}, slot {slot}, ray {ray:?}: {actual:?} vs {want:?}"
                );
            }
        }
    }
}

#[test]
fn parses_the_four_real_offset_layouts() {
    let resolver = CalibrationResolver::new(CalibrationPolicy::PreferNewest);
    let cases = [
        (
            1,
            v1_offset(40.0, 113),
            LensProjectionModel::PinholePolynomialV1,
            0,
            None,
        ),
        (
            2,
            v2_offset(45.0, 113),
            LensProjectionModel::PinholePolynomialV2,
            4,
            None,
        ),
        (
            3,
            v3_offset(50.0, 113),
            LensProjectionModel::OmniRadtan,
            5,
            Some(2.0),
        ),
        (
            6,
            v6_offset(55.0, 113),
            LensProjectionModel::OmniRadtanPro,
            13,
            Some(2.0),
        ),
    ];

    for (version, value, model, coefficient_count, xi) in cases {
        let candidate = CalibrationCandidate::new(version, Some("bare".into()), value);
        let result = resolver
            .resolve(
                &[candidate],
                &OpticalConfig::new(Housing::None, Environment::Air),
            )
            .expect("valid offset should parse");

        assert_eq!(result.offset_version, version);
        assert_eq!(result.offset_flags, FLAGS);
        assert_eq!(result.canvas_width, 200);
        assert_eq!(result.canvas_height, 100);
        assert_eq!(result.lenses[0].model, model);
        assert_eq!(
            result.lenses[0].distortion_coefficients.len(),
            coefficient_count
        );
        assert_eq!(result.lenses[0].xi, xi);
        assert_eq!(result.lenses[0].lens_type, 113);
    }
}

#[test]
fn v1_retains_native_fields_and_prepares_the_explicit_native_default() {
    let result = CalibrationResolver::default()
        .resolve(
            &[CalibrationCandidate::new(1, None, v1_offset(40.0, 78))],
            &OpticalConfig::default(),
        )
        .expect("V1 metadata remains inspectable");

    result.validate_for_stitching().unwrap();
    let lens = &result.lenses[0];
    assert_eq!(lens.radius, Some(40.0));
    assert_eq!(lens.fx, 40.0);
    assert!(lens.distortion_coefficients.is_empty());
    let prepared = lens.polynomial_projection.unwrap();
    assert_eq!(
        prepared.coefficient_source,
        insta360_rs::PolynomialCoefficientSource::NativeDefault
    );
    assert!(prepared.reference_fov_from_default);
    assert_eq!(prepared.coefficients, [1.0, 0.0, 0.0, 0.0]);
    assert!((prepared.focal_scale - 2.0 / 190.0_f64.to_radians()).abs() < 1.0e-12);
}

#[test]
fn polynomial_serde_compatibility_requires_refresh_and_preserves_encoded_fields() {
    let calibration = CalibrationResolver::default()
        .resolve(
            &[CalibrationCandidate::new(
                1,
                Some("bare".into()),
                v1_offset(40.0, 113),
            )],
            &OpticalConfig::new(Housing::None, Environment::Air),
        )
        .unwrap();
    let prepared = calibration.lenses[0].polynomial_projection.unwrap();
    assert_eq!(
        prepared.coefficient_source,
        insta360_rs::PolynomialCoefficientSource::NativeLensTable
    );
    assert_eq!(prepared.reference_full_fov_degrees, 200.0);
    assert!(!prepared.reference_fov_from_default);
    let mut encoded = serde_json::to_value(&calibration).unwrap();
    for lens in encoded["lenses"].as_array_mut().unwrap() {
        lens.as_object_mut()
            .unwrap()
            .remove("polynomial_projection");
    }
    let mut restored: insta360_rs::ResolvedCalibration = serde_json::from_value(encoded).unwrap();
    assert!(restored.validate_for_stitching().is_err());
    for lens in &mut restored.lenses {
        lens.validate().expect("old metadata is still inspectable");
        lens.refresh_polynomial_projection().unwrap();
    }
    restored.validate_for_stitching().unwrap();
    assert_eq!(restored.raw_offset, calibration.raw_offset);
    assert_eq!(restored.lenses[0].radius, Some(40.0));
    assert!(restored.lenses[0].distortion_coefficients.is_empty());
    assert_eq!(restored.lenses[0].polynomial_projection, Some(prepared));
}

#[test]
fn singular_v2_polynomial_stays_inspectable_but_cannot_render() {
    let calibration = CalibrationResolver::default()
        .resolve(
            &[CalibrationCandidate::new(
                2,
                Some("bare".into()),
                v2_offset(45.0, 113),
            )],
            &OpticalConfig::new(Housing::None, Environment::Air),
        )
        .unwrap();
    assert_eq!(
        calibration.lenses[0].distortion_coefficients,
        [1.0, -0.1, 0.01, -0.001]
    );
    assert!(calibration.lenses[0].polynomial_projection.is_none());
    assert!(matches!(
        calibration.validate_for_stitching(),
        Err(Error::MissingCalibration(_))
    ));
    let frames = [
        insta360_rs::LensFrame::new(100, 100, vec![100; 30_000]).unwrap(),
        insta360_rs::LensFrame::new(100, 100, vec![100; 30_000]).unwrap(),
    ];
    assert!(matches!(
        insta360_rs::CpuStitcher::new().stitch_with_orientation(
            &frames,
            &calibration,
            insta360_rs::EquirectangularProjection {
                width: 64,
                height: 32
            },
            insta360_rs::Orientation::IDENTITY
        ),
        Err(Error::MissingCalibration(_))
    ));
}

#[test]
fn deserialized_calibration_requires_its_projection_parameters() {
    for (version, value, parameter) in [
        (2, v2_offset(45.0, 113), "radius"),
        (3, v3_offset(50.0, 113), "xi"),
        (6, v6_offset(55.0, 113), "xi"),
    ] {
        let calibration = CalibrationResolver::default()
            .resolve(
                &[CalibrationCandidate::new(
                    version,
                    Some("bare".into()),
                    value,
                )],
                &OpticalConfig::new(Housing::None, Environment::Air),
            )
            .unwrap();
        let mut json = serde_json::to_value(calibration).unwrap();
        json["lenses"][0].as_object_mut().unwrap().remove(parameter);
        let restored: insta360_rs::ResolvedCalibration = serde_json::from_value(json).unwrap();
        assert!(matches!(
            restored.validate_for_stitching(),
            Err(Error::MissingCalibration(_))
        ));
    }
}

#[test]
fn chooses_the_newest_usable_real_schema() {
    let candidates = vec![
        CalibrationCandidate::new(1, Some("bare".into()), v1_offset(40.0, 113)),
        CalibrationCandidate::new(3, Some("bare".into()), v3_offset(50.0, 113)),
        CalibrationCandidate::new(6, Some("bare".into()), "2_broken"),
    ];

    let result = CalibrationResolver::default()
        .resolve(
            &candidates,
            &OpticalConfig::new(Housing::None, Environment::Air),
        )
        .expect("V3 should be selected after rejecting invalid V6");

    assert_eq!(result.offset_version, 3);
    assert_eq!(result.lenses[0].fx, 50.0);
}

#[test]
fn rejects_cross_generation_counts_and_mismatched_footer_version() {
    let wrong_count = CalibrationCandidate::new(3, Some("bare".into()), v6_offset(50.0, 113));
    let wrong_footer = CalibrationCandidate::new(
        6,
        Some("bare".into()),
        v6_offset(50.0, 113).replace("394240", "197632"),
    );

    for candidate in [wrong_count, wrong_footer] {
        let error = CalibrationResolver::default()
            .resolve(
                &[candidate],
                &OpticalConfig::new(Housing::None, Environment::Air),
            )
            .expect_err("schema mismatch must be rejected");
        assert!(matches!(error, Error::MissingCalibration(_)));
    }
}

#[test]
fn metadata_resolution_never_substitutes_original_and_current() {
    let metadata = InsvMetadata {
        camera_name: Some("Insta360 X5".into()),
        offsets: vec![
            offset(6, false, v6_offset(55.0, 113)),
            offset(6, true, v6_offset(45.0, 113)),
        ],
        ..InsvMetadata::default()
    };
    let resolver = CalibrationResolver::default();

    let current = resolver
        .resolve_metadata(
            &metadata,
            &OpticalConfig::new(Housing::None, Environment::Air),
            OffsetSource::Current,
        )
        .expect("current offset");
    let original = resolver
        .resolve_metadata(
            &metadata,
            &OpticalConfig::new(Housing::None, Environment::Air),
            OffsetSource::Original,
        )
        .expect("original offset");

    assert_eq!(current.lenses[0].fx, 55.0);
    assert_eq!(current.offset_source, OffsetSource::Current);
    assert_eq!(original.lenses[0].fx, 45.0);
    assert_eq!(original.offset_source, OffsetSource::Original);
}

#[test]
fn metadata_resolution_accepts_an_already_converted_x5_offset() {
    let metadata = InsvMetadata {
        camera_name: Some("Insta360 X5".into()),
        offsets: vec![offset(6, false, v6_offset(55.0, 117))],
        ..InsvMetadata::default()
    };

    let result = CalibrationResolver::default()
        .resolve_metadata(
            &metadata,
            &OpticalConfig::new(Housing::InvisibleDiveCase, Environment::Underwater),
            OffsetSource::Current,
        )
        .expect("lens type 117 is already X5 diving-water geometry");

    assert_eq!(result.profile_name.as_deref(), Some("InvisibleDiveWater"));
    assert_eq!(result.lenses[0].lens_type, 117);
}

#[test]
fn strict_auto_uses_the_encoded_x5_lens_type_when_accessory_state_is_absent() {
    let metadata = InsvMetadata {
        camera_name: Some("Insta360 X5".into()),
        offsets: vec![offset(6, false, v6_offset(55.0, 113))],
        profiles: vec![coefficient_profile("InvisibleDiveWater", [0.1; 6])],
        ..InsvMetadata::default()
    };

    let result = CalibrationResolver::default()
        .resolve_metadata(&metadata, &OpticalConfig::default(), OffsetSource::Current)
        .expect("base X5 lens type is unambiguous");

    assert_eq!(result.profile_name.as_deref(), Some("bare"));
    assert_eq!(result.lenses[0].lens_type, 113);
}

#[test]
fn strict_auto_converts_the_recorded_x5_dive_case_pro_state() {
    let bare = [0.0, 0.03159, -0.00008415, 0.000002201, -1.284e-8, 0.0];
    let underwater = [0.000238, 0.03112, 0.000007306, 0.0000004427, -3.892e-9, 0.0];
    let metadata = InsvMetadata {
        camera_name: Some("Insta360 X5".into()),
        offsets: vec![offset(6, false, v6_offset(55.0, 113))],
        profiles: vec![
            coefficient_profile("bare", bare),
            coefficient_profile("InvisibleDiveWater", underwater),
        ],
        offset_state: Some(OffsetState::DiveCaseProUnderwater),
        blend_angle: Some(190),
        ..InsvMetadata::default()
    };

    let result = CalibrationResolver::default()
        .resolve_metadata(&metadata, &OpticalConfig::default(), OffsetSource::Current)
        .expect("recorded Dive Case Pro underwater state is authoritative");

    assert_eq!(
        result.profile_name.as_deref(),
        Some("InvisibleDiveWaterPro")
    );
    assert!(result.lenses.iter().all(|lens| lens.lens_type == 119));
    assert!(result
        .lens_geometry
        .into_iter()
        .flatten()
        .all(|geometry| geometry.blend_angle_recorded));
}

#[test]
fn explicit_setup_overrides_recorded_state_and_inconclusive_auto_is_rejected() {
    let explicit = InsvMetadata {
        camera_name: Some("Insta360 X5".into()),
        offsets: vec![offset(6, false, v6_offset(55.0, 113))],
        offset_state: Some(OffsetState::DiveCaseProUnderwater),
        ..InsvMetadata::default()
    };
    let result = CalibrationResolver::default()
        .resolve_metadata(
            &explicit,
            &OpticalConfig::new(Housing::None, Environment::Air),
            OffsetSource::Current,
        )
        .expect("an explicit caller selection has highest authority");
    assert_eq!(result.profile_name.as_deref(), Some("bare"));

    let inconclusive = InsvMetadata {
        offset_state: Some(OffsetState::Automatic),
        guard_detected_type: Some(GuardDetectedType::Unknown),
        ..explicit
    };
    assert!(CalibrationResolver::default()
        .resolve_metadata(
            &inconclusive,
            &OpticalConfig::default(),
            OffsetSource::Current,
        )
        .is_err());
}

#[test]
fn metadata_resolution_uses_the_registered_x3_lens_geometry() {
    let metadata = InsvMetadata {
        camera_name: Some("insta360-x3".into()),
        offsets: vec![offset(6, false, v6_offset(55.0, 70))],
        blend_angle: Some(188),
        ..InsvMetadata::default()
    };

    let result = CalibrationResolver::default()
        .resolve_metadata(&metadata, &OpticalConfig::default(), OffsetSource::Current)
        .expect("X3 aliases and lens ID 70 are registered");

    assert_eq!(result.camera_model, Some(CameraModel::X3));
    assert_eq!(result.profile_name.as_deref(), Some("bare"));
    for geometry in result.lens_geometry {
        let geometry = geometry.expect("registered render geometry");
        assert_eq!(geometry.full_fov_degrees, 200.0);
        assert_eq!(geometry.blend_angle_degrees, 188.0);
        assert!(geometry.blend_angle_recorded);
    }
}

#[test]
fn metadata_resolution_rejects_camera_lens_and_setup_mismatches() {
    let wrong_lens = InsvMetadata {
        camera_name: Some("Insta360 X3".into()),
        offsets: vec![offset(6, false, v6_offset(55.0, 113))],
        ..InsvMetadata::default()
    };
    assert!(CalibrationResolver::default()
        .resolve_metadata(
            &wrong_lens,
            &OpticalConfig::default(),
            OffsetSource::Current
        )
        .is_err());

    let wrong_setup = InsvMetadata {
        camera_name: Some("Insta360 X3".into()),
        offsets: vec![offset(6, false, v6_offset(55.0, 70))],
        ..InsvMetadata::default()
    };
    assert!(CalibrationResolver::default()
        .resolve_metadata(
            &wrong_setup,
            &OpticalConfig::new(Housing::InvisibleDiveCase, Environment::Underwater),
            OffsetSource::Current,
        )
        .is_err());
}

#[test]
fn x5_v6_conversion_uses_lens_id_curves_despite_different_embedded_descriptors() {
    let bare = [0.0, 0.03159, -0.00008415, 0.000002201, -1.284e-8, 0.0];
    let coefficients = [0.000238, 0.03112, 0.000007306, 0.0000004427, -3.892e-9, 0.0];
    let profile = coefficient_profile("InvisibleDiveWater", coefficients);
    let parsed = ParsedEmbeddedProfile::parse(&profile).expect("known profile protobuf");
    assert_eq!(
        parsed.payload,
        EmbeddedProfilePayload::SixCoefficientTransform(coefficients)
    );

    let metadata = InsvMetadata {
        camera_name: Some("Insta360 X5".into()),
        offsets: vec![offset(6, false, v6_offset(55.0, 113))],
        profiles: vec![coefficient_profile("bare", bare), profile],
        ..InsvMetadata::default()
    };
    let result = CalibrationResolver::default()
        .resolve_metadata(
            &metadata,
            &OpticalConfig::new(Housing::InvisibleDiveCase, Environment::Underwater),
            OffsetSource::Current,
        )
        .expect("registered lens curves provide portable conversion geometry");

    assert_eq!(result.profile_name.as_deref(), Some("InvisibleDiveWater"));
    assert_eq!(result.lenses[0].lens_type, 117);
    assert_eq!(result.lenses[1].lens_type, 117);
    assert_eq!(result.lenses[0].fx, result.lenses[0].fy);
    assert_ne!(result.lenses[0].fx, 55.0);
    // Independent reference: 65-decimal arithmetic, Taylor-series sin/cos,
    // and Gauss-Jordan elimination for the 0.1-degree sampled least-squares
    // system (source 0..100 degrees, target 0..95 degrees, exclusive ends).
    // Its normal matrix has condition number ~4.1e9: last-bit platform math
    // differences move the radial coefficients by ~1e-8 while the resulting
    // pixel radii agree within ~1e-11. Check the geometry across the field of
    // view rather than a platform-specific snapshot of those coefficients.
    let expected_focal = 52.006_819_512_460_94;
    assert!(
        (result.lenses[0].fx - expected_focal).abs() < 1e-9,
        "converted focal length: {} versus {expected_focal} pixels",
        result.lenses[0].fx
    );
    for (angle_degrees, expected_radius) in [
        (0.0_f64, 0.0),
        (1.0, 0.302_568_744_271_646_15),
        (10.0, 3.030_861_029_251_668_4),
        (30.0, 9.196_536_555_521),
        (45.0, 13.933_454_060_153_126),
        (60.0, 18.693_648_673_700_26),
        (75.0, 23.395_674_663_108_636),
        (90.0, 27.969_367_905_431_312),
        (94.9, 29.387_628_968_142_344),
        (95.0, 29.415_820_331_153_87),
    ] {
        let lens = &result.lenses[0];
        let theta = angle_degrees.to_radians();
        let u = theta.sin() / (theta.cos() + lens.xi.unwrap());
        let radius = lens.fx
            * (u + lens.distortion_coefficients[..5]
                .iter()
                .enumerate()
                .map(|(index, coefficient)| coefficient * u.powi(3 + 2 * index as i32))
                .sum::<f64>());
        assert!(
            (radius - expected_radius).abs() < 1e-9,
            "radial projection at {angle_degrees} degrees: {radius} versus {expected_radius} pixels"
        );
    }
    assert_eq!(result.lenses[0].distortion_coefficients[4], 0.0);
    assert_eq!(result.lenses[0].distortion_coefficients[5], 0.06);
    assert_eq!(result.lenses[0].distortion_coefficients[12], 0.13);
    assert!(result.raw_offset.contains("_117_"));
}

#[test]
fn x5_conversion_does_not_require_embedded_named_profiles() {
    let metadata = InsvMetadata {
        camera_name: Some("Insta360 X5".into()),
        offsets: vec![offset(6, false, v6_offset(55.0, 113))],
        ..InsvMetadata::default()
    };
    let result = CalibrationResolver::default()
        .resolve_metadata(
            &metadata,
            &OpticalConfig::new(Housing::InvisibleDiveCase, Environment::Underwater),
            OffsetSource::Current,
        )
        .expect("physical curves are selected by registered lens ID");
    assert_eq!(result.lenses[0].lens_type, 117);
    assert!((result.lenses[0].fx - 52.006_819_512_460_94).abs() < 1e-9);
}

#[test]
fn parses_classifier_profile_payload() {
    let name = "invisibleDive";
    let mut payload = vec![0x0a, name.len() as u8];
    payload.extend_from_slice(name.as_bytes());
    payload.extend([0x10, 0x02]);
    let parsed = ParsedEmbeddedProfile::parse(&EmbeddedProfile {
        name: name.into(),
        payload,
    })
    .expect("classifier protobuf");

    assert_eq!(
        parsed.payload,
        EmbeddedProfilePayload::ClassificationValue(2)
    );
}

fn coefficient_profile(name: &str, coefficients: [f64; 6]) -> EmbeddedProfile {
    let mut payload = vec![0x0a, name.len() as u8];
    payload.extend_from_slice(name.as_bytes());
    for coefficient in coefficients {
        payload.push(0x11);
        payload.extend_from_slice(&coefficient.to_le_bytes());
    }
    EmbeddedProfile {
        name: name.into(),
        payload,
    }
}

#[test]
fn pro_housing_revisions_have_distinct_geometry_and_do_not_double_convert() {
    for (state, housing, environment, id, name) in [
        (
            OffsetState::DiveCase2023Underwater,
            Housing::InvisibleDiveCase,
            Environment::Underwater,
            117,
            "InvisibleDiveWater",
        ),
        (
            OffsetState::DiveCaseProUnderwater,
            Housing::DiveCasePro,
            Environment::Underwater,
            119,
            "InvisibleDiveWaterPro",
        ),
        (
            OffsetState::DiveCaseProAboveWater,
            Housing::DiveCasePro,
            Environment::Air,
            120,
            "InvisibleDiveAirPro",
        ),
    ] {
        let raw = v6_offset(55.0, id);
        let metadata = InsvMetadata {
            camera_name: Some("Insta360 X5".into()),
            offsets: vec![offset(6, false, raw.clone())],
            offset_state: Some(state),
            ..InsvMetadata::default()
        };
        let result = CalibrationResolver::default()
            .resolve_metadata(&metadata, &OpticalConfig::default(), OffsetSource::Current)
            .unwrap();
        assert_eq!(result.raw_offset, raw);
        assert_eq!(result.lenses[0].fx, 55.0);
        assert_eq!(result.profile_name.as_deref(), Some(name));
        let resolution = result.optical_resolution.unwrap();
        assert_eq!(resolution.effective.housing, housing);
        assert_eq!(resolution.effective.environment, environment);
        assert_eq!(
            (resolution.source_lens_id, resolution.target_lens_id),
            (id, id)
        );
    }
    let original = v6_offset(55.0, 113);
    let metadata = InsvMetadata {
        camera_name: Some("Insta360 X5".into()),
        offsets: vec![offset(6, false, original)],
        offset_state: Some(OffsetState::DiveCaseProUnderwater),
        ..InsvMetadata::default()
    };
    let resolver = CalibrationResolver::default();
    let underwater = resolver
        .resolve_metadata(&metadata, &OpticalConfig::default(), OffsetSource::Current)
        .unwrap();
    let air = resolver
        .resolve_metadata(
            &metadata,
            &OpticalConfig {
                environment: Environment::Air,
                ..OpticalConfig::default()
            },
            OffsetSource::Current,
        )
        .unwrap();
    assert_eq!(underwater.lenses[0].lens_type, 119);
    assert_eq!(air.lenses[0].lens_type, 120);
    assert_ne!(underwater.lenses[0].fx, air.lenses[0].fx);
    assert_eq!(underwater.lenses[0].cx, air.lenses[0].cx);
    assert_eq!(underwater.lenses[0].orientation, air.lenses[0].orientation);
    assert_eq!(underwater.lenses[0].translation, air.lenses[0].translation);
    assert_eq!(
        underwater.lenses[0].distortion_coefficients[5..],
        air.lenses[0].distortion_coefficients[5..]
    );
}

#[test]
fn explicit_optics_override_unknown_detection_and_conflicts_are_typed() {
    let metadata = InsvMetadata {
        camera_name: Some("Insta360 X5".into()),
        offsets: vec![offset(6, false, v6_offset(55.0, 113))],
        offset_state: Some(OffsetState::Automatic),
        guard_detected_type: Some(GuardDetectedType::Unknown),
        ..InsvMetadata::default()
    };
    let resolver = CalibrationResolver::default();
    assert!(resolver
        .resolve_metadata(&metadata, &OpticalConfig::default(), OffsetSource::Current)
        .is_err());
    assert_eq!(
        resolver
            .resolve_metadata(
                &metadata,
                &OpticalConfig::new(Housing::None, Environment::Air),
                OffsetSource::Current
            )
            .unwrap()
            .lenses[0]
            .lens_type,
        113
    );
    let contradictory = OpticalConfig {
        lens_accessory: LensAccessory::ProtectorA,
        ..OpticalConfig::new(Housing::DiveCasePro, Environment::Underwater)
    };
    assert!(matches!(
        resolver.resolve_metadata(&metadata, &contradictory, OffsetSource::Current),
        Err(Error::ConflictingOptics { .. })
    ));
}

#[test]
fn sensor_crop_must_fit_before_scaling_or_reusing_a_normalized_canvas() {
    use insta360_rs::container::CropWindow;

    let mut metadata = InsvMetadata {
        camera_name: Some("Insta360 X5".into()),
        offsets: vec![offset(6, false, v6_offset(55.0, 113))],
        ..InsvMetadata::default()
    };
    let resolve = |metadata: &InsvMetadata| {
        CalibrationResolver::default().resolve_metadata(
            metadata,
            &OpticalConfig::default(),
            OffsetSource::Current,
        )
    };
    assert!(resolve(&metadata).is_ok());
    // The calibration is 100 pixels per eye. Validate the sensor rectangle
    // even if it already matches the destination or needs a different scale.
    let mut with_crop = |source, destination, x_offset, y_offset| {
        metadata.crop_window = Some(CropWindow {
            source_width: source,
            source_height: source,
            destination_width: destination,
            destination_height: destination,
            x_offset,
            y_offset,
            unknown_fields: vec![],
        });
        resolve(&metadata)
    };
    for (source, destination, margin) in
        [(100, 100, 0), (120, 100, 10), (121, 100, 10), (120, 90, 15)]
    {
        for (x_offset, y_offset, valid) in [
            (-margin, margin, true),
            (margin, -margin, true),
            (-margin - 1, 0, false),
            (0, margin + 1, false),
            (i32::MAX, i32::MIN, false),
        ] {
            assert_eq!(
                with_crop(source, destination, x_offset, y_offset).is_ok(),
                valid,
                "{source} to {destination} at ({x_offset}, {y_offset})"
            );
        }
    }
    for (source, destination) in [(0, 100), (100, 0), (99, 100), (1, u32::MAX)] {
        assert!(matches!(
            with_crop(source, destination, 0, 0),
            Err(Error::MissingCalibration(message)) if message.contains("sensor crop")
        ));
    }
}

#[test]
fn sensor_crop_is_center_aware_and_does_not_crop_an_encoded_canvas_twice() {
    let original = CalibrationResolver::default()
        .resolve_embedded_offset(
            &offset(6, false, v6_offset(55.0, 113)),
            &OpticalConfig::default(),
        )
        .unwrap();
    let width = original.canvas_width / 2;
    let height = original.canvas_height;
    let crop = insta360_rs::container::CropWindow {
        source_width: width,
        source_height: height,
        destination_width: width - 8,
        destination_height: height - 12,
        x_offset: 2,
        y_offset: -3,
        unknown_fields: vec![],
    };
    let mut metadata = InsvMetadata {
        camera_name: Some("Insta360 X5".into()),
        offsets: vec![offset(6, false, original.raw_offset.clone())],
        crop_window: Some(crop.clone()),
        ..InsvMetadata::default()
    };
    let cropped = CalibrationResolver::default()
        .resolve_metadata(&metadata, &OpticalConfig::default(), OffsetSource::Current)
        .unwrap();
    assert_eq!(cropped.canvas_width, 2 * (width - 8));
    assert_eq!(cropped.canvas_height, height - 12);
    for i in 0..2 {
        assert_eq!(
            cropped.lenses[i].cx,
            original.lenses[i].cx - 6.0 - i as f64 * 8.0
        );
        assert_eq!(cropped.lenses[i].cy, original.lenses[i].cy - 3.0);
        assert_eq!(cropped.lenses[i].fx, original.lenses[i].fx);
        assert_eq!(
            cropped.lenses[i].distortion_coefficients,
            original.lenses[i].distortion_coefficients
        );
    }
    assert!(
        cropped
            .optical_resolution
            .as_ref()
            .unwrap()
            .sensor_crop_applied
    );
    // Construct a recorded offset already in the destination canvas, independently
    // of the normalization routine and its raw-offset serialization behavior.
    let fields = metadata.offsets[0]
        .value
        .split('_')
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let mut fields = fields;
    for start in [1, 28] {
        fields[start + 24] = (2 * (width - 8)).to_string();
        fields[start + 25] = (height - 12).to_string();
    }
    metadata.offsets[0].value = fields.join("_");
    let already = CalibrationResolver::default()
        .resolve_metadata(&metadata, &OpticalConfig::default(), OffsetSource::Current)
        .unwrap();
    assert!(!already.optical_resolution.unwrap().sensor_crop_applied);
    assert_eq!(already.lenses[0].cx, original.lenses[0].cx);
}

#[test]
fn optical_configuration_serialization_and_concurrent_resolution_stress() {
    let old = serde_json::json!({"optical_setup":"StrictAuto","calibration_policy":"PreferNewest","stabilization":"Off","seam_mode":"Fixed","backend":"Cpu","projection":null});
    assert!(serde_json::from_value::<insta360_rs::StitchConfig>(old)
        .unwrap_err()
        .to_string()
        .contains("optical_setup"));
    let config = insta360_rs::StitchConfig::underwater_photogrammetry(Housing::Auto).unwrap();
    assert_eq!(
        config.optics,
        OpticalConfig {
            environment: Environment::Underwater,
            ..OpticalConfig::default()
        }
    );
    assert_eq!(
        config.underwater_color.mode,
        insta360_rs::UnderwaterColorMode::Off
    );
    assert_eq!(
        serde_json::from_str::<insta360_rs::StitchConfig>(&serde_json::to_string(&config).unwrap())
            .unwrap(),
        config
    );
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                let metadata = InsvMetadata {
                    camera_name: Some("Insta360 X5".into()),
                    offsets: vec![offset(6, false, v6_offset(55.0, 119))],
                    offset_state: Some(OffsetState::DiveCaseProUnderwater),
                    ..InsvMetadata::default()
                };
                for _ in 0..256 {
                    let value = CalibrationResolver::default()
                        .resolve_metadata(
                            &metadata,
                            &OpticalConfig::default(),
                            OffsetSource::Current,
                        )
                        .unwrap();
                    assert_eq!(value.lenses[0].lens_type, 119);
                    assert_eq!(value.lenses[0].fx, 55.0);
                    assert_eq!(
                        value.optical_resolution.unwrap().effective.housing,
                        Housing::DiveCasePro
                    );
                }
            });
        }
    });
}

#[test]
fn x5_bare_underwater_is_inspectable_but_cannot_cover_a_panorama() {
    let resolver = CalibrationResolver::default();
    let mut metadata = InsvMetadata {
        camera_name: Some("A3".into()),
        offsets: vec![offset(6, false, v6_offset(55.0, 114))],
        ..InsvMetadata::default()
    };
    let inspection = resolver.inspect_metadata_optics(&metadata, OffsetSource::Current);
    assert_eq!(inspection.encoded_lens_id, Some(114));
    assert_eq!(
        inspection.detected,
        Some(OpticalConfig::new(Housing::None, Environment::Underwater))
    );
    for angle in [None, Some(190)] {
        metadata.blend_angle = angle;
        let error = resolver
            .resolve_metadata(&metadata, &OpticalConfig::default(), OffsetSource::Current)
            .unwrap_err();
        assert!(error.to_string().contains("158 degrees"));
    }
}

#[test]
fn unverified_offset_states_report_ambiguity_and_preserve_explicit_override() {
    for state in [
        OffsetState::FilterJoystick,
        OffsetState::G01Protect,
        OffsetState::Other(99),
    ] {
        let metadata = InsvMetadata {
            camera_name: Some("C9".into()),
            offsets: vec![offset(6, false, v6_offset(55.0, 193))],
            offset_state: Some(state),
            ..InsvMetadata::default()
        };
        let resolver = CalibrationResolver::default();
        let inspection = resolver.inspect_metadata_optics(&metadata, OffsetSource::Current);
        assert_eq!(inspection.encoded_lens_id, Some(193));
        assert!(inspection
            .ambiguity
            .unwrap()
            .contains(&state.raw_value().to_string()));
        assert!(resolver
            .resolve_metadata(&metadata, &OpticalConfig::default(), OffsetSource::Current)
            .is_err());
        let selection = OpticalConfig {
            mounting_accessory: MountingAccessory::Auto,
            ..OpticalConfig::new(Housing::None, Environment::Air)
        };
        let calibration = resolver
            .resolve_metadata(&metadata, &selection, OffsetSource::Current)
            .unwrap();
        assert_eq!(calibration.lenses[0].lens_type, 193);
        let report = calibration.optical_resolution.unwrap();
        assert_eq!(report.requested, selection);
        assert_eq!(report.detected, OpticalConfig::default());
        assert_eq!(
            report.effective,
            OpticalConfig::new(Housing::None, Environment::Air)
        );
        for invalid in [
            OpticalConfig {
                lens_accessory: LensAccessory::Auto,
                ..selection
            },
            OpticalConfig {
                mounting_accessory: MountingAccessory::DiveBuddy,
                ..selection
            },
        ] {
            assert!(resolver
                .resolve_metadata(&metadata, &invalid, OffsetSource::Current)
                .is_err());
        }
    }
}

#[test]
fn known_incompatible_lens_accessories_require_explicit_correction() {
    let resolver = CalibrationResolver::default();
    let mut metadata = InsvMetadata {
        camera_name: Some("Insta360 X5".into()),
        offsets: vec![offset(6, false, v6_offset(55.0, 113))],
        ..InsvMetadata::default()
    };
    let auto = OpticalConfig::default();
    let explicit = OpticalConfig {
        mounting_accessory: MountingAccessory::Auto,
        ..OpticalConfig::new(Housing::None, Environment::Air)
    };
    for state in [None, Some(OffsetState::Common)] {
        metadata.offset_state = state;
        for accessory in [
            LensAccessoryType::DivingHousing,
            LensAccessoryType::WideAngleNd16,
            LensAccessoryType::UvFilterNd32,
            LensAccessoryType::WideAngle180,
            LensAccessoryType::NdFilter,
        ] {
            metadata.lens_accessory_type = Some(accessory);
            assert!(resolver
                .inspect_metadata_optics(&metadata, OffsetSource::Current)
                .ambiguity
                .is_some());
            assert!(matches!(
                resolver.resolve_metadata(&metadata, &auto, OffsetSource::Current),
                Err(Error::MissingCalibration(_))
            ));
            assert_eq!(
                resolver
                    .resolve_metadata(&metadata, &explicit, OffsetSource::Current)
                    .unwrap()
                    .lenses[0]
                    .lens_type,
                113
            );
        }
        for accessory in [
            None,
            Some(LensAccessoryType::Standard),
            Some(LensAccessoryType::Other(500)),
        ] {
            metadata.lens_accessory_type = accessory;
            assert_eq!(
                resolver
                    .resolve_metadata(&metadata, &auto, OffsetSource::Current)
                    .unwrap()
                    .lenses[0]
                    .lens_type,
                113
            );
        }
    }
    for (state, accessory, expected) in [
        (
            OffsetState::DiveCase2023Underwater,
            LensAccessoryType::DivingHousing,
            117,
        ),
        (OffsetState::Nd32, LensAccessoryType::NdFilter, 115),
        (OffsetState::Nd32, LensAccessoryType::Nd32, 115),
    ] {
        metadata.offset_state = Some(state);
        metadata.lens_accessory_type = Some(accessory);
        assert_eq!(
            resolver
                .resolve_metadata(&metadata, &auto, OffsetSource::Current)
                .unwrap()
                .lenses[0]
                .lens_type,
            expected
        );
    }
}

#[test]
fn encoded_housing_supplies_the_missing_medium_for_a_generic_housing_declaration() {
    let resolver = CalibrationResolver::default();
    for (lens, housing, environment) in [
        (117, Housing::InvisibleDiveCase, Environment::Underwater),
        (118, Housing::InvisibleDiveCase, Environment::Air),
        (119, Housing::DiveCasePro, Environment::Underwater),
        (120, Housing::DiveCasePro, Environment::Air),
    ] {
        let mut metadata = InsvMetadata {
            camera_name: Some("Insta360 X5".into()),
            offsets: vec![offset(6, false, v6_offset(55., lens))],
            lens_accessory_type: Some(LensAccessoryType::DivingHousing),
            ..InsvMetadata::default()
        };
        let expected = OpticalConfig::new(housing, environment);
        let probe = resolver.inspect_metadata_optics(&metadata, OffsetSource::Current);
        assert_eq!(probe.detected, Some(expected));
        let calibration = resolver
            .resolve_metadata(&metadata, &OpticalConfig::default(), OffsetSource::Current)
            .unwrap();
        assert_eq!(calibration.lenses[0].lens_type, lens);
        assert_eq!(calibration.optical_resolution.unwrap().effective, expected);
        metadata.offset_state = Some(OffsetState::Common);
        assert!(resolver
            .resolve_metadata(&metadata, &OpticalConfig::default(), OffsetSource::Current)
            .is_err());
    }
}

#[test]
fn shared_module_ids_require_their_recorded_optical_convention() {
    let resolver = CalibrationResolver::default();
    for (name, id) in [("Insta360 Sphere", 59), ("Insta360 PC", 33)] {
        let metadata = InsvMetadata {
            camera_name: Some(name.into()),
            offsets: vec![offset(6, false, v6_offset(55., id))],
            ..InsvMetadata::default()
        };
        let reference = insta360_rs::profile::inspection_camera(&metadata).unwrap();
        assert_eq!(reference.canonical_name, name);
        let model = CameraModel::Unknown(name.into());
        assert!(insta360_rs::profile::optical_lens_profile(Some(&model), id).is_none());
        let inspection = resolver.inspect_metadata_optics(&metadata, OffsetSource::Current);
        assert_eq!(inspection.encoded_lens_id, Some(id));
        assert!(inspection.ambiguity.is_some());
        assert!(inspection.detected.is_none());
        assert!(matches!(
            resolver.resolve_metadata(&metadata, &OpticalConfig::default(), OffsetSource::Current),
            Err(Error::MissingCalibration(_))
        ));
    }
}

#[test]
fn unrecognized_names_preserve_identity_and_the_resolved_optical_geometry() {
    use insta360_rs::profile::optical_lens_profile;
    let resolver = CalibrationResolver::default();
    for (name, lens, family, selection) in [
        (
            "Future Camera",
            113,
            "X5",
            OpticalConfig::new(Housing::DiveCasePro, Environment::Air),
        ),
        ("Insta360 Nano", 193, "X6", OpticalConfig::default()),
        (
            "Future Camera",
            71,
            "X4",
            OpticalConfig::new(Housing::InvisibleDiveCase, Environment::Air),
        ),
        ("Future Camera", 86, "X3", OpticalConfig::default()),
        ("Future Camera", 87, "X4", OpticalConfig::default()),
    ] {
        let resolve = |camera: &str| {
            resolver
                .resolve_metadata(
                    &InsvMetadata {
                        camera_name: Some(camera.into()),
                        offsets: vec![offset(6, false, v6_offset(55., lens))],
                        ..InsvMetadata::default()
                    },
                    &selection,
                    OffsetSource::Current,
                )
                .unwrap()
        };
        let mut result = resolve(name);
        let reference = resolve(family);
        assert_eq!(result.camera_model, Some(CameraModel::Unknown(name.into())));
        result.validate_for_stitching().unwrap();
        let target = result.lenses[0].lens_type;
        for index in [0, 1] {
            let mask = |camera| {
                optical_lens_profile(camera, target)
                    .unwrap()
                    .mask_for_lens(index)
            };
            assert_eq!(
                mask(result.camera_model.as_ref()),
                mask(reference.camera_model.as_ref())
            );
        }
        result.camera_model.clone_from(&reference.camera_model);
        assert_eq!(result, reference);
    }
}

#[test]
fn stale_x5_projection_fallbacks_remain_inspectable_without_rendering() {
    let current = CalibrationResolver::default()
        .resolve_embedded_offset(
            &offset(6, false, v6_offset(55., 115)),
            &OpticalConfig::with_lens_accessory(LensAccessory::ProtectorS),
        )
        .unwrap();
    current.validate_for_stitching().unwrap();
    for (id, fov, blend) in [(114, 190., 186.), (115, 194., 190.)] {
        let mut json = serde_json::to_value(&current).unwrap();
        for lens in json["lenses"].as_array_mut().unwrap() {
            lens["lens_type"] = id.into();
        }
        for geometry in json["lens_geometry"].as_array_mut().unwrap() {
            geometry["full_fov_degrees"] = fov.into();
            geometry["blend_angle_degrees"] = blend.into();
        }
        let restored: insta360_rs::ResolvedCalibration = serde_json::from_value(json).unwrap();
        restored.validate().unwrap();
        assert!(restored
            .validate_for_stitching()
            .unwrap_err()
            .to_string()
            .contains("obsolete X5 geometry"));
        assert!(fit_metashape(&restored, 0, 100, 100)
            .unwrap_err()
            .to_string()
            .contains("obsolete X5 geometry"));
    }
}

#[test]
fn only_identifiable_stale_x4_conversions_require_the_factory_offset_again() {
    let selection = OpticalConfig::with_lens_accessory(LensAccessory::ProtectorA);
    for source in [71, 107] {
        let metadata = InsvMetadata {
            camera_name: Some("Insta360 X4".into()),
            offsets: vec![offset(6, false, v6_offset(55., source))],
            ..InsvMetadata::default()
        };
        let calibration = CalibrationResolver::default()
            .resolve_metadata(&metadata, &selection, OffsetSource::Current)
            .unwrap();
        assert_eq!(calibration.lenses[0].lens_type, 107);
        let mut restored: insta360_rs::ResolvedCalibration =
            serde_json::from_str(&serde_json::to_string(&calibration).unwrap()).unwrap();
        restored.validate_for_stitching().unwrap();
        fit_metashape(&restored, 0, 100, 100).unwrap();
        if source == 71 {
            restored.lenses[1].distortion_coefficients[4] = 0.01;
            restored.validate().unwrap();
            for error in [
                restored.validate_for_stitching().unwrap_err(),
                fit_metashape(&restored, 1, 100, 100).unwrap_err(),
            ] {
                assert!(error.to_string().contains("obsolete X4 guard conversion"));
            }
        }
    }
}

#[test]
fn dual_lens_extrinsics_match_studio_dual_mount_reference_cases() {
    #[derive(serde::Deserialize)]
    struct Case {
        angles: [f64; 3],
        lens: usize,
        mount_xyzw: [f64; 4],
    }
    #[derive(serde::Deserialize)]
    struct References {
        cases: Vec<Case>,
        held_out: Vec<Case>,
        bounds: Vec<Case>,
    }

    let reference: References =
        serde_json::from_str(include_str!("studio_projection/cases.json")).unwrap();
    let studio_to_body =
        insta360_rs::Orientation::from_axis_angle([0.0, 1.0, 0.0], std::f64::consts::PI).unwrap();
    let mut checked = 0usize;

    for case in reference
        .cases
        .into_iter()
        .chain(reference.held_out)
        .chain(reference.bounds)
    {
        let [a, b, c] = case.angles;
        let record = |cx: f64| {
            vec![
                2.0, 55.0, 55.5, cx, 50.0, a, b, c, 0.0, 0.0, 0.0, 0.01, -0.002, 0.0003, 0.0, 0.0,
                0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 200.0, 100.0, 131.0,
            ]
        };
        let encoded = encode_records(6, &[record(50.0), record(150.0)]);
        let metadata = InsvMetadata {
            camera_name: Some("Insta360 X4 Air".into()),
            offsets: vec![offset(6, false, encoded)],
            ..InsvMetadata::default()
        };
        let calibration = CalibrationResolver::default()
            .resolve_metadata(&metadata, &OpticalConfig::default(), OffsetSource::Current)
            .unwrap();
        let actual = calibration.lenses[case.lens].orientation;
        let [x, y, z, w] = case.mount_xyzw;
        let studio_mount = insta360_rs::Orientation::new(w, x, y, z).unwrap();
        let expected = studio_mount * studio_to_body;
        let dot = (actual.w * expected.w
            + actual.x * expected.x
            + actual.y * expected.y
            + actual.z * expected.z)
            .abs();
        assert!(
            dot > 1.0 - 1e-12,
            "lens {} angles {:?}: dot={dot}, actual={actual:?}, expected={expected:?}",
            case.lens,
            case.angles,
        );
        checked += 1;
    }
    assert_eq!(checked, 16);
}
