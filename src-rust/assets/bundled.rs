//! Direct access to the checked-in Insta360 and Studio payloads.

use super::{validate_relative_path, AssetError, AssetProvider, AssetResult, ModelBundle};

/// Manifest for the original resources embedded through the data dependencies.
pub const BUNDLED_MANIFEST: &str = include_str!("model-bundle.json");

/// Loads licensed resources embedded at compile time, without filesystem access.
#[derive(Debug, Clone, Copy, Default)]
pub struct BundledAssetProvider;

impl BundledAssetProvider {
    /// Reads and validates the bundled descriptors; payloads are verified when loaded.
    ///
    /// ```
    /// use insta360_rs::assets::{AssetPolicy, BundledAssetProvider};
    ///
    /// let bundle = BundledAssetProvider::manifest()?;
    /// let model = bundle.load_verified(
    ///     &BundledAssetProvider,
    ///     "camera-accessory-svm-0db3a7a0-xml",
    ///     AssetPolicy::Required,
    /// )?;
    /// assert!(model.is_some());
    /// # Ok::<(), insta360_rs::assets::AssetError>(())
    /// ```
    pub fn manifest() -> AssetResult<ModelBundle> {
        let bundle: ModelBundle = serde_json::from_str(BUNDLED_MANIFEST)
            .map_err(|error| AssetError::InvalidManifest(error.to_string()))?;
        bundle.validate()?;
        Ok(bundle)
    }
}

impl AssetProvider for BundledAssetProvider {
    fn load(&self, relative_path: &str) -> AssetResult<Option<Vec<u8>>> {
        validate_relative_path(relative_path)?;
        // Studio's X5/X4 Air torch resolver requests one suffix, but the
        // distribution contains two. Keep a single canonical resource.
        let relative_path = match relative_path {
            "data/761dd84e.xml"
            | "data/761dd84e.xml.xml"
            | "models/cameraaccessory/761dd84e.xml.xml" => "models/cameraaccessory/761dd84e.xml",
            path => path,
        };
        Ok(payloads()
            .find(|(path, _)| *path == relative_path)
            .map(|(_, bytes)| bytes.to_vec()))
    }
}

fn payloads() -> impl Iterator<Item = &'static (&'static str, &'static [u8])> {
    insta360_rs_data_core::PAYLOADS
        .iter()
        .chain(insta360_rs_data_ai_stitch_video::PAYLOADS)
        .chain(insta360_rs_data_enhancement::PAYLOADS)
        .chain(insta360_rs_data_underwater_model_a::PAYLOADS)
        .chain(insta360_rs_data_underwater_model_b::PAYLOADS)
        .chain(insta360_rs_data_underwater_resources::PAYLOADS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::{AssetKind, AssetPolicy, AssetQualification, OpenCvLinearSvm};

    #[test]
    fn every_bundled_payload_matches_manifest_and_source_digest() {
        let bundle = BundledAssetProvider::manifest().unwrap();
        let paths: std::collections::HashSet<_> = payloads().map(|(path, _)| *path).collect();
        assert_eq!(
            paths.len(),
            payloads().count(),
            "duplicate data-crate paths"
        );
        assert_eq!(bundle.assets.len(), paths.len());
        for descriptor in &bundle.assets {
            let asset = bundle
                .load_verified(&BundledAssetProvider, &descriptor.id, AssetPolicy::Required)
                .unwrap()
                .unwrap();
            if descriptor.provenance.normalization.as_deref() == Some("identity") {
                assert_eq!(
                    descriptor.provenance.source_sha256.as_deref(),
                    Some(descriptor.sha256.as_str()),
                    "{} must preserve the original source bytes",
                    descriptor.path
                );
            } else {
                assert!(matches!(
                    descriptor.id.as_str(),
                    "underwater-model197-part0" | "underwater-model197-part1"
                ));
                assert_eq!(
                    descriptor.provenance.source_sha256.as_deref(),
                    Some("53a24a86a41673adfbb56709cda53ec16584801d8918ad5ee0306f5027a92d5e")
                );
            }
            assert_eq!(
                descriptor.compatibility.qualification,
                AssetQualification::Unqualified,
            );
            if matches!(
                descriptor.kind,
                AssetKind::AccessoryDetectorSvm | AssetKind::CoolingShellDetectorSvm
            ) {
                OpenCvLinearSvm::parse_xml(&asset.bytes).unwrap();
            }
        }
        let video = bundle.group("ai-seam-studio-video-13001").unwrap();
        assert_eq!(video.members.len(), 6);
        assert_eq!(
            video.compatibility.qualification,
            AssetQualification::Unqualified
        );
        assert!(video.members.iter().any(|id| id == "desktop-ai-stitcher"));
        for member in &video.members {
            let asset = bundle.asset(member).unwrap();
            assert_eq!(asset.kind, AssetKind::AiStitch);
            assert_eq!(asset.compatibility, video.compatibility);
        }
    }

    #[test]
    fn selected_video_model_matches_the_bundled_studio_catalog() {
        let bundle = BundledAssetProvider::manifest().unwrap();
        let catalog = bundle
            .load_verified(
                &BundledAssetProvider,
                "studio-model-catalog",
                AssetPolicy::Required,
            )
            .unwrap()
            .unwrap();
        let catalog: serde_json::Value = serde_json::from_slice(&catalog.bytes).unwrap();
        let entries = catalog["model_config"].as_array().unwrap();
        let ids: std::collections::HashSet<_> = entries
            .iter()
            .map(|entry| entry["id"].as_u64().unwrap())
            .collect();
        assert_eq!(ids.len(), 87);
        assert_eq!(ids.len(), entries.len());
        let video = entries.iter().find(|entry| entry["id"] == 13001).unwrap();
        let group = bundle.group("ai-seam-studio-video-13001").unwrap();
        for member in &group.members {
            let asset = bundle.asset(member).unwrap();
            let kind = if member == "desktop-ai-stitcher" {
                "mnn_model"
            } else {
                "coreml_model"
            };
            let basename = video[kind]["model"].as_str().unwrap();
            assert!(asset
                .provenance
                .source_path
                .as_deref()
                .unwrap()
                .split('/')
                .any(|part| part == basename));
        }
    }

    #[test]
    fn evidence_covers_every_catalog_variant_and_import() {
        let bundle = BundledAssetProvider::manifest().unwrap();
        let evidence: serde_json::Value =
            serde_json::from_str(include_str!("../../docs/insv-evidence/sources.json")).unwrap();
        let catalog = bundle
            .load_verified(
                &BundledAssetProvider,
                "studio-model-catalog",
                AssetPolicy::Required,
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            evidence["model_catalog_sha256"],
            super::super::sha256(&catalog.bytes).to_hex()
        );
        let catalog: serde_json::Value = serde_json::from_slice(&catalog.bytes).unwrap();
        let entries = catalog["model_config"].as_array().unwrap();
        assert_eq!(evidence["models"].as_object().unwrap().len(), entries.len());
        for entry in entries {
            let variants = evidence["models"][entry["id"].to_string()]
                .as_object()
                .unwrap();
            let descriptors = entry
                .as_object()
                .unwrap()
                .iter()
                .filter(|(key, _)| key.ends_with("_model"));
            assert_eq!(variants.len(), descriptors.clone().count());
            for (kind, descriptor) in descriptors {
                assert_eq!(variants[kind]["name"], descriptor["model"]);
                assert_eq!(variants[kind]["platforms"], descriptor["platform"]);
            }
        }
        let assets = evidence["bundled_assets"].as_object().unwrap();
        assert_eq!(assets.len(), bundle.assets.len());
        for asset in &bundle.assets {
            let record = &assets[&asset.id];
            assert_eq!(
                record["import_release"].as_str(),
                asset.provenance.sdk_release.as_deref()
            );
            assert_eq!(
                record["source_sha256"].as_str(),
                asset.provenance.source_sha256.as_deref()
            );
            assert!(!record["exact_matches"].as_array().unwrap().is_empty());
        }
        for (id, name) in [
            (54, "desktop-colorplus-lut"),
            (207, "desktop-deflicker-86ccba0d"),
            (13001, "desktop-ai-stitcher"),
        ] {
            let variant = &evidence["models"][id.to_string()]["mnn_model"];
            assert_eq!(variant["sha256"], bundle.asset(name).unwrap().sha256);
        }
    }

    #[test]
    fn torch_xml_aliases_are_exact_and_preserve_the_canonical_digest() {
        let bundle = BundledAssetProvider::manifest().unwrap();
        let canonical = bundle
            .load_verified(
                &BundledAssetProvider,
                "camera-accessory-svm-761dd84e-xml",
                AssetPolicy::Required,
            )
            .unwrap()
            .unwrap();
        for alias in [
            "data/761dd84e.xml.xml",
            "data/761dd84e.xml",
            "models/cameraaccessory/761dd84e.xml.xml",
        ] {
            let bytes = BundledAssetProvider.load(alias).unwrap().unwrap();
            assert_eq!(bytes, canonical.bytes);
            OpenCvLinearSvm::parse_xml(&bytes).unwrap();
        }
        assert!(BundledAssetProvider
            .load("models/cameraaccessory/2780de8f.xml.xml")
            .unwrap()
            .is_none());
        assert!(BundledAssetProvider
            .load("data/../data/761dd84e.xml.xml")
            .is_err());
    }

    #[test]
    fn data_crate_manifests_match_the_public_bundle() {
        let bundle = BundledAssetProvider::manifest().unwrap();
        let mut assets = Vec::new();
        let mut groups = Vec::new();
        for (manifest, payloads) in [
            (
                insta360_rs_data_ai_stitch_video::MANIFEST,
                insta360_rs_data_ai_stitch_video::PAYLOADS,
            ),
            (
                insta360_rs_data_core::MANIFEST,
                insta360_rs_data_core::PAYLOADS,
            ),
            (
                insta360_rs_data_enhancement::MANIFEST,
                insta360_rs_data_enhancement::PAYLOADS,
            ),
            (
                insta360_rs_data_underwater_model_a::MANIFEST,
                insta360_rs_data_underwater_model_a::PAYLOADS,
            ),
            (
                insta360_rs_data_underwater_model_b::MANIFEST,
                insta360_rs_data_underwater_model_b::PAYLOADS,
            ),
            (
                insta360_rs_data_underwater_resources::MANIFEST,
                insta360_rs_data_underwater_resources::PAYLOADS,
            ),
        ] {
            let data: ModelBundle = serde_json::from_str(manifest).unwrap();
            data.validate().unwrap();
            assert_eq!(data.bundle_version, bundle.bundle_version);
            assert_eq!(data.assets.len(), payloads.len());
            for descriptor in &data.assets {
                assert!(payloads.iter().any(|(path, _)| *path == descriptor.path));
            }
            assets.extend(data.assets);
            groups.extend(data.groups);
        }
        assets.sort_by(|a, b| a.id.cmp(&b.id));
        let mut expected = bundle.assets;
        expected.sort_by(|a, b| a.id.cmp(&b.id));
        assert_eq!(assets, expected);
        let mut expected_groups = bundle.groups;
        let index = expected_groups
            .iter()
            .position(|group| group.id == "underwater-ai-studio-5-9-10")
            .unwrap();
        let underwater = expected_groups.remove(index);
        assert_eq!(underwater.id, "underwater-ai-studio-5-9-10");
        assert_eq!(underwater.members.len(), 9);
        groups.sort_by(|a, b| a.id.cmp(&b.id));
        expected_groups.sort_by(|a, b| a.id.cmp(&b.id));
        assert_eq!(groups, expected_groups);
    }

    #[test]
    fn underwater_chunks_reconstruct_original_before_model_decoding() {
        let mut bytes = Vec::new();
        for payload in [
            insta360_rs_data_underwater_model_a::PAYLOADS[0].1,
            insta360_rs_data_underwater_model_b::PAYLOADS[0].1,
        ] {
            bytes.extend_from_slice(payload);
        }
        assert_eq!(bytes.len(), 15_009_214);
        assert_eq!(
            super::super::sha256(&bytes).to_hex(),
            "53a24a86a41673adfbb56709cda53ec16584801d8918ad5ee0306f5027a92d5e"
        );
    }

    #[test]
    fn bundled_provider_rejects_invalid_paths_and_handles_missing_assets() {
        assert!(BundledAssetProvider
            .load("models/missing.ins")
            .unwrap()
            .is_none());
        for path in [
            "../model-bundle.json",
            "/models/ai_stitcher.ins",
            "models/../ai_stitcher.ins",
        ] {
            assert!(matches!(
                BundledAssetProvider.load(path),
                Err(AssetError::InvalidAssetPath(_))
            ));
        }
    }
}
