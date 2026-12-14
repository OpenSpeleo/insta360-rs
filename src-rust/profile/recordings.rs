//! Recording layouts established by the real fixture corpus. Keep these
//! independent of model recognition: an unknown layout is still archivable.

use super::CameraProfile;
use crate::container::{
    FileCategory, FileRotation, InsvMetadata, PanoRecordTrackOrder, PanoRecordType, StreamType,
    VideoPtsMapType,
};
use crate::CameraModel;

#[derive(Clone, Copy, Debug)]
/// A measured native dual-track HEVC mode at 30000/1001 fps.
pub(crate) struct NativeCapture {
    firmware: &'static str,
    sensor: (u32, u32),
    crop: (u32, u32),
    #[cfg(feature = "media")]
    pub lens_width: u32,
    strict_layout: bool,
}

impl NativeCapture {
    pub fn matches_metadata(self, metadata: &InsvMetadata) -> bool {
        metadata.firmware.as_deref() == Some(self.firmware)
            && metadata.reverse_video_track_order == Some(true)
            && metadata.video_pts_map_type == Some(VideoPtsMapType::ReadingInExposureFile)
            && metadata.crop_window.as_ref().is_some_and(|crop| {
                (crop.source_width, crop.source_height) == self.sensor
                    && (crop.destination_width, crop.destination_height) == self.crop
                    && (crop.x_offset, crop.y_offset) == (0, 0)
                    && (!self.strict_layout || crop.unknown_fields.is_empty())
            })
            && (!self.strict_layout
                || (metadata.file_rotation == Some(FileRotation::Degrees0)
                    && metadata.file_category == Some(FileCategory::DoubleFisheyePanorama)
                    && metadata.stream_type == Some(StreamType::DualStreamTracksReversed)
                    && metadata.pano_record_type == Some(PanoRecordType::MultiTrack)
                    && metadata.pano_record_track_order
                        == Some(PanoRecordTrackOrder::Track0IsStream10)
                    && !metadata.unknown_fields.iter().any(|f| {
                        matches!(f.number, 27 | 62 | 64 | 65 | 79 | 80 | 129 | 130 | 131)
                    })))
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ReadoutPolicy {
    Recorded,
    Native(NativeCapture),
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct MotionRules {
    pub capture: Option<NativeCapture>,
    pub readout: ReadoutPolicy,
    #[cfg(feature = "media")]
    pub recover_damaged_runs: bool,
    #[cfg(feature = "media")]
    pub gravity_fallback: Option<std::time::Duration>,
}

#[cfg(feature = "media")]
#[derive(Clone, Copy)]
pub(crate) enum RowClock {
    AaaTimestamp,
    CounterAt(usize),
}

#[cfg(feature = "media")]
#[derive(Clone, Copy)]
pub(crate) struct IspLayout {
    pub record: u8,
    pub kind: u8,
    pub stride: u64,
    pub variant: u32,
}

#[cfg(feature = "media")]
#[derive(Clone, Copy)]
pub(crate) struct AuxiliaryLayout {
    pub thumbnail_variants: &'static [u32],
    pub simulation_stride: usize,
    pub simulation_clock: RowClock,
    pub isp: &'static [IspLayout],
    pub ae_flicker: bool,
}

#[derive(Default)]
pub(crate) struct RecordingFormats {
    pub motion: Option<MotionRules>,
    /// Sparse export can skip damaged pictures by seeking to a later GOP.
    #[cfg(feature = "media")]
    pub sparse_seeks: bool,
    #[cfg(feature = "media")]
    pub auxiliary: Option<AuxiliaryLayout>,
    #[cfg(feature = "media")]
    pub ilog_rec709_lut: Option<&'static str>,
}

const X4_MOTION: MotionRules = MotionRules {
    capture: None,
    readout: ReadoutPolicy::Native(NativeCapture {
        firmware: "v1.8.30_build1",
        sensor: (8000, 6000),
        crop: (5760, 5760),
        #[cfg(feature = "media")]
        lens_width: 2880,
        strict_layout: false,
    }),
    #[cfg(feature = "media")]
    recover_damaged_runs: true,
    #[cfg(feature = "media")]
    gravity_fallback: Some(std::time::Duration::from_secs(4)),
};

#[cfg(feature = "media")]
const X4_AUXILIARY: AuxiliaryLayout = AuxiliaryLayout {
    thumbnail_variants: &[0],
    simulation_stride: 258,
    simulation_clock: RowClock::AaaTimestamp,
    isp: &[],
    ae_flicker: false,
};

const X5_MOTION: MotionRules = MotionRules {
    capture: None,
    readout: ReadoutPolicy::Recorded,
    #[cfg(feature = "media")]
    recover_damaged_runs: false,
    #[cfg(feature = "media")]
    gravity_fallback: None,
};

#[cfg(feature = "media")]
const X5_AUXILIARY: AuxiliaryLayout = AuxiliaryLayout {
    thumbnail_variants: &[0],
    simulation_stride: 267,
    simulation_clock: RowClock::AaaTimestamp,
    isp: &[IspLayout {
        record: 28,
        kind: 1,
        stride: 12793,
        variant: 4,
    }],
    ae_flicker: true,
};

const X6_NATIVE: NativeCapture = NativeCapture {
    firmware: "v1.2.36",
    sensor: (7744, 7744),
    crop: (7680, 7680),
    #[cfg(feature = "media")]
    lens_width: 1920,
    strict_layout: true,
};

const X6_MOTION: MotionRules = MotionRules {
    capture: Some(X6_NATIVE),
    readout: ReadoutPolicy::Native(X6_NATIVE),
    #[cfg(feature = "media")]
    recover_damaged_runs: false,
    #[cfg(feature = "media")]
    gravity_fallback: None,
};

#[cfg(feature = "media")]
const X6_AUXILIARY: AuxiliaryLayout = AuxiliaryLayout {
    thumbnail_variants: &[0, 1],
    simulation_stride: 2048,
    simulation_clock: RowClock::CounterAt(45),
    isp: &[
        IspLayout {
            record: 28,
            kind: 1,
            stride: 1000,
            variant: 5,
        },
        IspLayout {
            record: 27,
            kind: 2,
            stride: 1344,
            variant: 5,
        },
    ],
    ae_flicker: true,
};

impl CameraProfile {
    pub(crate) fn recording_formats(&self) -> RecordingFormats {
        match self.camera {
            CameraModel::X4 => RecordingFormats {
                motion: Some(X4_MOTION),
                #[cfg(feature = "media")]
                sparse_seeks: true,
                #[cfg(feature = "media")]
                auxiliary: Some(X4_AUXILIARY),
                #[cfg(feature = "media")]
                ilog_rec709_lut: None,
            },
            CameraModel::X5 => RecordingFormats {
                motion: Some(X5_MOTION),
                #[cfg(feature = "media")]
                sparse_seeks: false,
                #[cfg(feature = "media")]
                auxiliary: Some(X5_AUXILIARY),
                #[cfg(feature = "media")]
                ilog_rec709_lut: Some("studio-i-log-x5-rec709"),
            },
            CameraModel::X6 => RecordingFormats {
                motion: Some(X6_MOTION),
                #[cfg(feature = "media")]
                sparse_seeks: false,
                #[cfg(feature = "media")]
                auxiliary: Some(X6_AUXILIARY),
                #[cfg(feature = "media")]
                ilog_rec709_lut: Some("studio-i-log-x6-rec709"),
            },
            _ => RecordingFormats::default(),
        }
    }
}

impl InsvMetadata {
    /// Resolve file processing through the same alias registry as calibration.
    pub fn camera_profile(&self) -> Option<&'static CameraProfile> {
        self.camera_name
            .as_deref()
            .and_then(super::camera_profile_for_name)
    }

    /// Whether Studio offers AI stitching for this panoramic camera family.
    /// Runtime resources and optical compatibility are checked separately.
    pub fn supports_ai_stitching(&self) -> bool {
        !self.has_unsupported_projection()
            && matches!(
                self.camera_profile().map(|profile| &profile.camera),
                Some(
                    CameraModel::X3
                        | CameraModel::X4
                        | CameraModel::X4Air
                        | CameraModel::X5
                        | CameraModel::X6
                )
            )
    }

    /// Camera-matched display LUT, independent of whether the clip is I-Log.
    #[cfg(feature = "media")]
    pub fn ilog_rec709_lut(&self) -> Option<&'static str> {
        self.camera_profile()?.recording_formats().ilog_rec709_lut
    }
}
