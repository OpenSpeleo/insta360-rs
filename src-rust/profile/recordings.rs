//! Recorded camera conventions shared by inspection and processing.

use super::CameraProfile;
use crate::container::InsvMetadata;

impl InsvMetadata {
    /// Resolve file processing through the same alias registry as calibration.
    pub fn camera_profile(&self) -> Option<&'static CameraProfile> {
        self.camera_name
            .as_deref()
            .and_then(super::camera_profile_for_name)
    }

    /// Whether the projection permits AI stitching. The shared video model
    /// consumes projected overlap, so camera identity is immaterial. Renderer
    /// preparation checks the actual geometry, model and runtime resources.
    pub fn supports_ai_stitching(&self) -> bool {
        !self.has_unsupported_projection()
    }

    /// Camera-matched display LUT, independent of whether the clip is I-Log.
    /// A color profile may exist independently of panoramic lens calibration.
    #[cfg(feature = "media")]
    pub fn ilog_rec709_lut(&self) -> Option<&'static str> {
        use crate::CameraModel;
        match self.camera_profile().map(|profile| &profile.camera) {
            Some(CameraModel::X5) => Some("studio-i-log-x5-rec709"),
            Some(CameraModel::X6) => Some("studio-i-log-x6-rec709"),
            _ => {
                let name = self.camera_name.as_deref()?;
                let matches = |model| super::normalized_name_eq(name, model);
                if matches("Ace Pro 2") || matches("Insta360 Ace Pro 2") {
                    Some("studio-i-log-ace-pro-2-rec709")
                } else if matches("Luna") || matches("Insta360 Luna") {
                    Some("studio-i-log-luna-rec709")
                } else {
                    None
                }
            }
        }
    }
}
