//! Independent image classification cases using recorded pixels and factory offsets.
use super::recording_corpus::for_each_recording;
use insta360_rs::{
    container::{decode_metadata_record, LensAccessoryType, OffsetState},
    media::resolve_chapter_calibration,
    optics::OpticalEvidence,
    InputSet, LensAccessory, RecordingSequence, StitchConfig,
};
use std::sync::atomic::AtomicBool;

#[test]
#[ignore = "requires hydrated recording corpus"]
fn lfs_image_accessory_detection() {
    for_each_recording(|recording| {
        let Some(case) = recording.sdk.get("image_detection") else {
            return;
        };
        let mut sequence =
            RecordingSequence::single(InputSet::discover(recording.path()).unwrap()).unwrap();
        let chapter = &mut sequence.chapters[0];
        let cancel = AtomicBool::new(false);
        let config = StitchConfig::default();
        // The unedited X5 declares underwater even though the clip shows
        // the Pro housing in a dry room. Never override a recorded choice.
        let recorded = resolve_chapter_calibration(chapter, &config, &cancel).unwrap();
        assert_eq!(recorded.lenses[0].lens_type, recording.target_lens);
        assert!(!recorded.optical_resolution.unwrap().guard_material_unknown);
        let metadata = &mut chapter.inspection.metadata;
        metadata.guard_detected_type = None;
        metadata.offset_state = Some(OffsetState::Automatic);
        metadata.lens_accessory_type = match case["class"].as_str().unwrap() {
            "housing" => Some(LensAccessoryType::DivingHousing),
            "guard" => None,
            other => panic!("unknown accessory class {other}"),
        };
        let result = resolve_chapter_calibration(chapter, &config, &cancel).unwrap();
        let resolution = result.optical_resolution.unwrap();
        assert_eq!(resolution.evidence, OpticalEvidence::ImageAlignment);
        assert_eq!(
            resolution.guard_material_unknown,
            case["target_lens"] == 108
        );
        if resolution.guard_material_unknown {
            assert_eq!(resolution.detected.lens_accessory, LensAccessory::Auto);
            assert_eq!(
                resolution.effective.lens_accessory,
                LensAccessory::ProtectorAS
            );
            assert_eq!(
                serde_json::to_value(&resolution).unwrap()["guard_material_unknown"],
                true
            );
        }
        for lens in result.lenses {
            assert_eq!(lens.lens_type, case["target_lens"].as_u64().unwrap() as u32);
        }

        // The same pixels are still decisive, but a corrupted declaration
        // cannot authorize trying unrelated optical profiles.
        let metadata = &mut chapter.inspection.metadata;
        let malformed = if metadata.lens_accessory_type == Some(LensAccessoryType::DivingHousing) {
            metadata.offset_state = None;
            [0xa2, 4, 1, 10] // field 68 with the wrong wire type
        } else {
            [0xd2, 11, 1, 17] // field 186 with the wrong wire type
        };
        metadata
            .unknown_fields
            .extend(decode_metadata_record(&malformed).unwrap().unknown_fields);
        let error = resolve_chapter_calibration(chapter, &config, &cancel).unwrap_err();
        assert!(error.to_string().contains("invalid recorded"), "{error}");
        let correction = StitchConfig {
            housing: resolution.effective.housing,
            environment: resolution.effective.environment,
            lens_accessory: resolution.effective.lens_accessory,
            ..config
        };
        let corrected = resolve_chapter_calibration(chapter, &correction, &cancel).unwrap();
        assert_eq!(corrected.lenses[0].lens_type, resolution.target_lens_id);
    });
}
