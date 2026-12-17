use insta360_rs::{RollingShutterCorrection, SeamBlend, SeamMode, StitchConfig};

#[test]
fn projection_requires_an_exact_representable_two_to_one_ratio() {
    use insta360_rs::EquirectangularProjection;

    for (width, height) in [(0, 0), (1, 1), (u32::MAX, u32::MAX), (u32::MAX, 1 << 31)] {
        assert!(EquirectangularProjection { width, height }
            .validate()
            .is_err());
    }
    for (width, height) in [(2, 1), (3840, 1920), (u32::MAX - 1, u32::MAX / 2)] {
        assert!(EquirectangularProjection { width, height }
            .validate()
            .is_ok());
    }
}

#[test]
fn older_configs_default_readout_policy_and_new_policies_round_trip() {
    let mut encoded = serde_json::to_value(StitchConfig::default()).unwrap();
    encoded.as_object_mut().unwrap().remove("rolling_shutter");
    let restored: StitchConfig = serde_json::from_value(encoded).unwrap();
    assert_eq!(restored.rolling_shutter, RollingShutterCorrection::Auto);
    for policy in [
        RollingShutterCorrection::Auto,
        RollingShutterCorrection::Off,
        RollingShutterCorrection::Required,
    ] {
        let config = StitchConfig {
            rolling_shutter: policy,
            ..StitchConfig::default()
        };
        let restored: StitchConfig =
            serde_json::from_slice(&serde_json::to_vec(&config).unwrap()).unwrap();
        assert_eq!(restored, config);
    }
}

#[test]
fn seam_blend_defaults_for_older_configs_and_round_trips_independently_of_alignment() {
    let mut encoded = serde_json::to_value(StitchConfig::default()).unwrap();
    assert_eq!(encoded["seam_blend"], "Auto");
    encoded.as_object_mut().unwrap().remove("seam_blend");
    let restored: StitchConfig = serde_json::from_value(encoded.clone()).unwrap();
    assert_eq!(restored.seam_blend, SeamBlend::Auto);

    for (name, blend) in [
        ("Auto", SeamBlend::Auto),
        ("SingleBand", SeamBlend::SingleBand),
        ("TwoBand", SeamBlend::TwoBand),
    ] {
        let config = StitchConfig {
            seam_mode: SeamMode::OpticalFlow,
            seam_blend: blend,
            ..StitchConfig::default()
        };
        let value = serde_json::to_value(&config).unwrap();
        assert_eq!(value["seam_blend"], name);
        assert_eq!(
            serde_json::from_value::<StitchConfig>(value).unwrap(),
            config
        );
    }
    encoded["seam_blend"] = serde_json::json!("OpticalFlow");
    assert!(serde_json::from_value::<StitchConfig>(encoded).is_err());
}

#[test]
fn optics_defaults_are_independent_and_explicit_absence_survives_round_trip() {
    use insta360_rs::{Environment, Housing, LensAccessory, MountingAccessory, OpticalConfig};

    let mut value = serde_json::to_value(StitchConfig::default()).unwrap();
    let all_auto = OpticalConfig {
        housing: Housing::Auto,
        environment: Environment::Auto,
        lens_accessory: LensAccessory::Auto,
        mounting_accessory: MountingAccessory::Auto,
    };
    assert_eq!(StitchConfig::default().optics, all_auto);
    let object = value.as_object_mut().unwrap();
    let optics = object.remove("optics").unwrap();
    for field in [
        "housing",
        "environment",
        "lens_accessory",
        "mounting_accessory",
    ] {
        assert_eq!(optics[field], "Auto");
        assert!(!object.contains_key(field));
    }
    let omitted: StitchConfig = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(omitted.optics, all_auto);

    value["optics"] = serde_json::json!({"environment": "Underwater", "lens_accessory": "None"});
    let partial: StitchConfig = serde_json::from_value(value).unwrap();
    assert_eq!(
        partial.optics,
        OpticalConfig {
            environment: Environment::Underwater,
            lens_accessory: LensAccessory::None,
            ..all_auto
        }
    );
    let explicit = StitchConfig {
        optics: OpticalConfig {
            housing: Housing::DiveCasePro,
            mounting_accessory: MountingAccessory::DiveBuddy,
            ..partial.optics
        },
        ..partial
    };
    let encoded = serde_json::to_value(&explicit).unwrap();
    assert_eq!(
        encoded["optics"],
        serde_json::json!({
            "housing": "DiveCasePro", "environment": "Underwater",
            "lens_accessory": "None", "mounting_accessory": "DiveBuddy",
        })
    );
    assert_eq!(
        serde_json::from_value::<StitchConfig>(encoded).unwrap(),
        explicit
    );
}

#[test]
fn invalid_optical_fields_cannot_silently_select_automatic_geometry() {
    let mut value = serde_json::to_value(StitchConfig::default()).unwrap();
    value["optics"]["lens_accesory"] = "None".into();
    let error = serde_json::from_value::<StitchConfig>(value).unwrap_err();
    assert!(error.to_string().contains("lens_accesory"));

    let mut value = serde_json::to_value(StitchConfig::default()).unwrap();
    value["housing"] = "DiveCasePro".into();
    let error = serde_json::from_value::<StitchConfig>(value).unwrap_err();
    assert!(error.to_string().contains("housing"));
}

#[test]
fn underwater_styles_keep_their_serialized_ids_and_reject_invalid_presets() {
    use insta360_rs::{UnderwaterColorMode, UnderwaterColorOptions, UnderwaterColorStyle};
    use serde_json::json;

    use UnderwaterColorStyle::{A, B, C, D};
    assert_eq!(UnderwaterColorStyle::ALL, [A, B, C, D]);
    for (preset, id, label) in [(A, 0, "A"), (B, 1, "B"), (C, 2, "C"), (D, 3, "D")] {
        let saved = json!({"mode": "Ai", "strength": null, "style": id});
        let restored: UnderwaterColorOptions = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(restored.mode, UnderwaterColorMode::Ai);
        assert_eq!(restored.style, Some(preset));
        assert_eq!(restored.effective_style(), preset);
        assert_eq!(preset.to_string(), label);
        assert_eq!(serde_json::to_value(restored).unwrap(), saved);
    }
    for invalid in [
        json!(-1),
        json!(4),
        json!(256),
        json!(1.5),
        json!("2"),
        json!(true),
    ] {
        let saved = json!({"mode": "Ai", "style": invalid});
        assert!(serde_json::from_value::<UnderwaterColorOptions>(saved).is_err());
    }
}
