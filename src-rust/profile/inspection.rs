//! Additional Studio identities independent of optical geometry.

use super::{normalized_name_eq, studio_provenance, ProfileProvenance};
use crate::container::{EvoStatusMode, InsvMetadata, UnknownMetadataValue};

/// Studio camera identity for metadata inspection only. A lens ID can occur
/// in more than one product. These observations must never select geometry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CameraReference {
    pub canonical_name: &'static str,
    pub aliases: &'static [&'static str],
    pub lens_ids: &'static [u32],
    pub provenance: ProfileProvenance,
}

// Constructor literals from arvrender::kAllCameras (0x4f142f8). Cross-check
// the IDs with ResolveCameraNameByCameraLensType (0x139dbe4), except for
// Sphere and PC, which need the additional evidence given below.
const fn reference(
    canonical_name: &'static str,
    aliases: &'static [&'static str],
    lens_ids: &'static [u32],
    evidence: &'static str,
) -> CameraReference {
    CameraReference {
        canonical_name,
        aliases,
        lens_ids,
        provenance: studio_provenance(evidence),
    }
}

const EVO: &str = "Insta360 EVO";
const REFERENCES: &[CameraReference] = &[
    reference("Insta360 4K", &[], &[4], "InstaCamera4K 0x13972d8"),
    reference(
        "Insta360 Nano",
        &["Nano"],
        &[2],
        "InstaCameraNano 0x1397334",
    ),
    reference("Insta360 Air", &["Air"], &[11], "InstaCameraAir 0x1397390"),
    reference(
        "Insta360 Lite",
        &["PanoClip"],
        &[15, 23],
        "InstaCameraPanoClip 0x1397448",
    ),
    reference(
        "Insta360 Nano S",
        &["Nano S"],
        &[16],
        "InstaCameraNanoS 0x13974a4",
    ),
    reference(
        EVO,
        &["EVO"],
        &[32],
        "InstaCameraEVO 0x139755c, 360 mode gate 0xd2bab0",
    ),
    reference(
        "Insta360 ONE H",
        &["ONE H"],
        &[45],
        "InstaCameraOneH 0x13976cc",
    ),
    reference(
        "Insta360 Sphere",
        &["Sphere"],
        &[59],
        "InstaCameraSphere 0x13977e0, ProtectionCaseOffset 0xd96748 for guard 59 only",
    ),
    reference(
        "Insta360 PC",
        &["PC"],
        &[33],
        "InstaCameraPC 0x13978f4, GetLensConfig 0x14e9968 branches on lens version 4",
    ),
    reference(
        "Insta360 DM",
        &["DM"],
        &[85, 109],
        "InstaCameraDM 0x1397c30",
    ),
    reference(
        "Antigravity A1",
        &["DE"],
        &[112, 154, 155],
        "InstaCameraDE 0x1397d44",
    ),
];

/// Additional names and lens IDs observed in Studio. Presence here does not
/// imply a recording format, projection, or a particular camera module.
pub fn camera_references() -> &'static [CameraReference] {
    REFERENCES
}

fn reference_for_name(name: &str) -> Option<&'static CameraReference> {
    REFERENCES.iter().find(|camera| {
        normalized_name_eq(name, camera.canonical_name)
            || camera
                .aliases
                .iter()
                .any(|alias| normalized_name_eq(name, alias))
    })
}

// The PC and Sphere selectors above collide with ONE R/RS IDs. Their
// additional lens or housing discriminator is absent from those profiles.
pub(crate) fn ambiguous_module(name: &str, lens: u32) -> bool {
    matches!(lens, 33 | 59)
        && reference_for_name(name).is_some_and(|reference| reference.lens_ids.contains(&lens))
}

/// Look up a declared camera name independently of its recording capabilities.
/// EVO requires explicit, consistent 360-degree evidence in tag 32.
pub fn inspection_camera(metadata: &InsvMetadata) -> Option<&'static CameraReference> {
    let reference = reference_for_name(metadata.camera_name.as_deref()?)?;
    if reference.canonical_name == EVO {
        let mut modes = metadata
            .unknown_fields
            .iter()
            .filter(|field| field.number == 32)
            .peekable();
        let panoramic =
            UnknownMetadataValue::Varint(u64::from(EvoStatusMode::Degrees360.raw_value()));
        if modes.peek().is_none() || !modes.all(|field| field.value == panoramic) {
            return None;
        }
    }
    Some(reference)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::container::UnknownMetadataField;
    use crate::profile::camera_profile_for_name;

    #[test]
    fn studio_references_are_separate_from_render_profiles() {
        for reference in camera_references() {
            for name in std::iter::once(&reference.canonical_name).chain(reference.aliases) {
                let metadata = InsvMetadata {
                    camera_name: Some(name.to_string()),
                    unknown_fields: vec![UnknownMetadataField {
                        number: 32,
                        value: UnknownMetadataValue::Varint(2),
                    }],
                    ..InsvMetadata::default()
                };
                assert_eq!(inspection_camera(&metadata), Some(reference));
                assert_eq!(camera_profile_for_name(name), None);
            }
        }
        assert_eq!(inspection_camera(&InsvMetadata::default()), None);
    }

    #[test]
    fn evo_excludes_unknown_stereo_and_contradictory_modes() {
        let mut metadata = InsvMetadata {
            camera_name: Some("EVO".into()),
            ..InsvMetadata::default()
        };
        assert!(inspection_camera(&metadata).is_none());
        for mode in [0, 1, 3] {
            metadata.unknown_fields = vec![UnknownMetadataField {
                number: 32,
                value: UnknownMetadataValue::Varint(mode),
            }];
            assert!(inspection_camera(&metadata).is_none());
            metadata.unknown_fields.push(UnknownMetadataField {
                number: 32,
                value: UnknownMetadataValue::Varint(2),
            });
            assert!(inspection_camera(&metadata).is_none());
        }
    }
}
