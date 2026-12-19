use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Product family recorded by Insta360 camera metadata.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum CameraModel {
    /// Original Insta360 ONE.
    One,
    /// ONE R modular camera; the encoded lens ID identifies its module.
    OneR,
    /// ONE RS modular camera, including its one-inch 360 module.
    OneRS,
    /// X4 Air (native B2), distinct from X4.
    X4Air,
    /// Insta360 ONE X (internally called One2).
    X1,
    /// Insta360 ONE X2.
    X2,
    /// Insta360 X3.
    X3,
    /// Insta360 X4.
    X4,
    /// Insta360 X5 (internally called A3).
    X5,
    /// Insta360 X6 (internally called C9).
    X6,
    /// Camera name not represented by the portable profile registry.
    Unknown(String),
}

impl CameraModel {
    /// Short display name shared by the SDK and its bindings.
    /// Unknown models retain their recorded name.
    pub fn display_name(&self) -> &str {
        match self {
            Self::One => "ONE",
            Self::OneR => "ONE R",
            Self::OneRS => "ONE RS",
            Self::X4Air => "X4 Air",
            Self::X1 => "X1",
            Self::X2 => "X2",
            Self::X3 => "X3",
            Self::X4 => "X4",
            Self::X5 => "X5",
            Self::X6 => "X6",
            Self::Unknown(name) => name,
        }
    }
}

/// Physical camera housing. `Auto` uses recorded state before encoded lens IDs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum Housing {
    #[default]
    Auto,
    None,
    VentureCase,
    DiveCase,
    SphericalDiveCase,
    InvisibleDiveCase,
    DiveCasePro,
}

/// Medium surrounding the camera or housing; independent of the housing model.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum Environment {
    #[default]
    Auto,
    Air,
    Underwater,
}

/// Lens-mounted accessory, distinct from a housing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum LensAccessory {
    #[default]
    Auto,
    None,
    ClipOnLensGuard,
    AdhesiveSphereLensGuard,
    ProtectorA,
    ProtectorS,
    ProtectorAS,
    Nd16,
    Nd32,
    Nd64,
    Nd128,
}

/// Camera mounting accessory. No unverified optical curve is inferred from a mount.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum MountingAccessory {
    #[default]
    Auto,
    None,
    DiveBuddy,
}

/// Physical optics requested for a recording. Each omitted component defaults
/// to automatic resolution, independently of explicit choices for the others.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct OpticalConfig {
    #[cfg_attr(feature = "cli", arg(long, value_enum, default_value_t))]
    pub housing: Housing,
    #[cfg_attr(feature = "cli", arg(long, value_enum, default_value_t))]
    pub environment: Environment,
    #[cfg_attr(feature = "cli", arg(long, value_enum, default_value_t))]
    pub lens_accessory: LensAccessory,
    #[cfg_attr(feature = "cli", arg(long, value_enum, default_value_t))]
    pub mounting_accessory: MountingAccessory,
}

impl OpticalConfig {
    /// Selects a housing and medium without a lens or mounting accessory.
    pub const fn new(housing: Housing, environment: Environment) -> Self {
        Self {
            housing,
            environment,
            lens_accessory: LensAccessory::None,
            mounting_accessory: MountingAccessory::None,
        }
    }

    /// Selects a bare camera's lens accessory in air.
    pub const fn with_lens_accessory(lens_accessory: LensAccessory) -> Self {
        Self {
            housing: Housing::None,
            environment: Environment::Air,
            lens_accessory,
            mounting_accessory: MountingAccessory::None,
        }
    }
}

/// Optional underwater color restoration; never enabled by housing detection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum UnderwaterColorMode {
    #[default]
    Off,
    Ai,
}

/// Trained underwater color preset. The discriminants are the stable style
/// identifiers in saved projects and the model manifest. Serde retains the
/// original 32-bit encoding for existing configurations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
#[serde(try_from = "u32", into = "u32")]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
#[cfg_attr(feature = "cli", value(rename_all = "verbatim"))]
pub enum UnderwaterColorStyle {
    #[default]
    A = 0,
    B = 1,
    C = 2,
    D = 3,
}

impl UnderwaterColorStyle {
    /// All supported styles in presentation order.
    pub const ALL: [Self; 4] = [Self::A, Self::B, Self::C, Self::D];
}

impl From<UnderwaterColorStyle> for u32 {
    fn from(style: UnderwaterColorStyle) -> Self {
        style as Self
    }
}

impl TryFrom<u32> for UnderwaterColorStyle {
    type Error = &'static str;

    fn try_from(id: u32) -> Result<Self, Self::Error> {
        Self::ALL
            .into_iter()
            .find(|&style| u32::from(style) == id)
            .ok_or("unknown underwater color style")
    }
}

impl std::fmt::Display for UnderwaterColorStyle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

/// Controls underwater restoration. Omitted values use the selected mode's defaults.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnderwaterColorOptions {
    #[serde(default)]
    pub mode: UnderwaterColorMode,
    pub strength: Option<f32>,
    /// AI preset, defaulting to [`UnderwaterColorStyle::A`] when omitted.
    pub style: Option<UnderwaterColorStyle>,
}

/// Version of the native projection encoded by an Insta360 lens offset.
///
/// The generation number is independent of both the camera generation and the
/// INSV trailer version.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ProjectionGeneration {
    /// Radius-based polynomial pinhole V1.
    V1,
    /// Four-coefficient polynomial pinhole V2.
    V2,
    /// Unified omnidirectional radtan V3.
    V3,
    /// Thirteen-coefficient unified omnidirectional V6.
    V6,
}

impl ProjectionGeneration {
    /// Converts a serialized offset version into a supported generation.
    pub const fn from_offset_version(version: u8) -> Option<Self> {
        match version {
            1 => Some(Self::V1),
            2 => Some(Self::V2),
            3 => Some(Self::V3),
            6 => Some(Self::V6),
            _ => None,
        }
    }

    /// Returns the integer stored in an offset's version field.
    pub const fn offset_version(self) -> u8 {
        match self {
            Self::V1 => 1,
            Self::V2 => 2,
            Self::V3 => 3,
            Self::V6 => 6,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum CalibrationPolicy {
    #[default]
    PreferNewest,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum Stabilization {
    /// Bypass motion correction.
    Off,
    /// Level the horizon while preserving the measured heading.
    FlowState,
    /// Level the horizon and hold the initial heading.
    #[default]
    DirectionLock,
    /// Request Studio's smoothing pipeline. Currently unavailable.
    StudioFlowState,
    /// Request Studio's fixed-heading pipeline. Currently unavailable.
    StudioDirectionLock,
}

/// Only implemented modes can reach a pose calculation.
#[derive(Clone, Copy, Debug)]
pub(crate) enum MotionMode {
    Off,
    FlowState,
    DirectionLock,
}

impl Stabilization {
    fn resolve(self) -> Result<MotionMode, &'static str> {
        match self {
            Self::Off => Ok(MotionMode::Off),
            Self::FlowState => Ok(MotionMode::FlowState),
            Self::DirectionLock => Ok(MotionMode::DirectionLock),
            Self::StudioFlowState | Self::StudioDirectionLock => {
                Err("Studio stabilization is missing the smoothing and projection pipeline")
            }
        }
    }

    /// Returns a mode limitation before inspecting source telemetry or render resources.
    pub fn unavailable_reason(self) -> Option<&'static str> {
        self.resolve().err()
    }

    /// Rejects algorithms without a rendering implementation, independent of the recording.
    pub fn validate_capabilities(self) -> crate::Result<()> {
        self.motion_mode().map(|_| ())
    }

    pub(crate) fn motion_mode(self) -> crate::Result<MotionMode> {
        self.resolve()
            .map_err(|reason| crate::Error::MissingCapability(reason.into()))
    }
}

/// Whether to correct rotation during each sensor's frame readout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum RollingShutterCorrection {
    /// Correct when a supported readout profile exists; report any omission.
    #[default]
    Auto,
    /// Apply only the global stabilization rotation.
    Off,
    /// Fail unless sensor readout correction can be established.
    Required,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ProcessingBackend {
    #[default]
    Auto,
    Cpu,
    Gpu,
}

/// The renderer that actually produced an output.
///
/// This is distinct from [`ProcessingBackend`]: an `Auto` request resolves to
/// either `Cpu` or `Gpu` before an export publishes output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum EffectiveBackend {
    #[default]
    Cpu,
    Gpu,
}

/// Portable adapter information that does not expose graphics-API types.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuAdapterInfo {
    pub name: String,
    pub backend: String,
    pub device_type: String,
    pub vendor: u32,
    pub device: u32,
    pub driver: String,
    pub driver_info: String,
}

/// Stable category for a GPU selection or execution failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum GpuFailureCode {
    NotCompiled,
    NoCompatibleAdapter,
    AdapterNotFound,
    UnsupportedLimits,
    DeviceRequest,
    ShaderValidation,
    OutOfMemory,
    DeviceLost,
    Submission,
    Readback,
}

impl GpuFailureCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotCompiled => "not_compiled",
            Self::NoCompatibleAdapter => "no_compatible_adapter",
            Self::AdapterNotFound => "adapter_not_found",
            Self::UnsupportedLimits => "unsupported_limits",
            Self::DeviceRequest => "device_request",
            Self::ShaderValidation => "shader_validation",
            Self::OutOfMemory => "out_of_memory",
            Self::DeviceLost => "device_lost",
            Self::Submission => "submission",
            Self::Readback => "readback",
        }
    }
}

/// Stage at which a GPU failure occurred.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum GpuFailureStage {
    Discovery,
    Preparation,
    Dispatch,
    Readback,
}

impl GpuFailureStage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Discovery => "discovery",
            Self::Preparation => "preparation",
            Self::Dispatch => "dispatch",
            Self::Readback => "readback",
        }
    }
}

/// Backend-neutral diagnostic retained when GPU selection or execution fails.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuFailure {
    pub code: GpuFailureCode,
    pub stage: GpuFailureStage,
    pub message: String,
    pub adapter: Option<GpuAdapterInfo>,
}

impl GpuFailure {
    pub fn new(code: GpuFailureCode, stage: GpuFailureStage, message: impl Into<String>) -> Self {
        Self {
            code,
            stage,
            message: message.into(),
            adapter: None,
        }
    }

    pub fn with_adapter(mut self, adapter: GpuAdapterInfo) -> Self {
        self.adapter = Some(adapter);
        self
    }
}

impl std::fmt::Display for GpuFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{} during GPU {}: {}",
            self.code.as_str(),
            self.stage.as_str(),
            self.message
        )
    }
}

/// Records the requested renderer, the renderer actually used, and any
/// non-fatal automatic fallback.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendReport {
    pub requested: ProcessingBackend,
    pub selected: EffectiveBackend,
    pub adapter: Option<GpuAdapterInfo>,
    pub fallback: Option<GpuFailure>,
}

impl BackendReport {
    pub fn cpu(requested: ProcessingBackend) -> Self {
        Self {
            requested,
            selected: EffectiveBackend::Cpu,
            adapter: None,
            fallback: None,
        }
    }

    pub fn gpu(requested: ProcessingBackend, adapter: GpuAdapterInfo) -> Self {
        Self {
            requested,
            selected: EffectiveBackend::Gpu,
            adapter: Some(adapter),
            fallback: None,
        }
    }

    pub fn cpu_fallback(requested: ProcessingBackend, failure: GpuFailure) -> Self {
        Self {
            requested,
            selected: EffectiveBackend::Cpu,
            adapter: None,
            fallback: Some(failure),
        }
    }
}

impl Default for BackendReport {
    fn default() -> Self {
        Self::cpu(ProcessingBackend::Auto)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum SeamMode {
    /// Calibrated fixed geometry without adaptive seam optimization.
    #[default]
    Fixed,
    /// Sparse feature tracking refines alignment within the calibrated overlap.
    Dynamic,
    /// Dense optical flow refines alignment within the calibrated overlap.
    OpticalFlow,
    /// Verified camera-model inference refines alignment within the overlap.
    Ai,
}

impl SeamMode {
    /// Returns a build limitation without opening a model or device.
    /// Source geometry and runtime resources are checked by renderer preparation.
    pub fn unavailable_reason(self) -> Option<&'static str> {
        match self {
            Self::Fixed | Self::Dynamic | Self::OpticalFlow => None,
            Self::Ai => crate::seam_ai::unavailable_reason(),
        }
    }

    /// Check the build and the projection of every chapter.
    pub fn unavailable_for(self, sequence: &crate::RecordingSequence) -> Option<&'static str> {
        self.unavailable_reason().or_else(|| {
            (self == Self::Ai
                && sequence
                    .chapters
                    .iter()
                    .any(|chapter| !chapter.inspection.metadata.supports_ai_stitching()))
            .then_some("AI stitching requires a dual-fisheye panorama in every part")
        })
    }

    /// Rejects an unsupported selection before model preparation or file creation.
    pub fn validate_for(self, sequence: &crate::RecordingSequence) -> crate::Result<()> {
        match self.unavailable_for(sequence) {
            Some(reason) => Err(crate::Error::MissingCapability(reason.into())),
            None => Ok(()),
        }
    }

    /// Rejects unavailable algorithms before media preparation or output creation.
    pub fn validate_capabilities(self) -> crate::Result<()> {
        match self.unavailable_reason() {
            Some(reason) => Err(crate::Error::MissingCapability(reason.into())),
            None => Ok(()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EquirectangularProjection {
    pub width: u32,
    pub height: u32,
}

impl EquirectangularProjection {
    pub fn validate(self) -> crate::Result<Self> {
        if self.width == 0 || self.height == 0 || self.height.checked_mul(2) != Some(self.width) {
            return Err(crate::Error::InvalidMedia(
                "equirectangular output must have a non-zero 2:1 size".into(),
            ));
        }
        Ok(self)
    }
}

/// How to combine corresponding lens samples after alignment and color correction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum SeamBlend {
    /// Use the blend established for the resolved optics.
    #[default]
    Auto,
    /// Apply the narrow detail weights directly to both corrected colors.
    SingleBand,
    /// Spread low-frequency illumination across the full valid overlap.
    TwoBand,
}

/// Controls conversion from a camera's recorded color profile to display RGB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ColorConversion {
    /// Convert positively identified, supported I-Log recordings to Rec.709.
    #[default]
    Auto,
    /// Keep the recorded color encoding for downstream grading.
    Preserve,
    /// Explicitly treat the input as I-Log using its camera's bundled Rec.709 LUT.
    ILogToRec709,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StitchConfig {
    /// Physical setup, resolved separately for each recording chapter.
    #[serde(default)]
    pub optics: OpticalConfig,
    #[serde(default)]
    pub underwater_color: UnderwaterColorOptions,
    pub calibration_policy: CalibrationPolicy,
    pub stabilization: Stabilization,
    #[serde(default)]
    pub rolling_shutter: RollingShutterCorrection,
    pub seam_mode: SeamMode,
    /// Independent of correspondence estimation and motion correction.
    #[serde(default)]
    pub seam_blend: SeamBlend,
    pub backend: ProcessingBackend,
    pub projection: Option<EquirectangularProjection>,
    /// Camera-specific I-Log conversion, applied after stitching.
    #[serde(default)]
    pub color_conversion: ColorConversion,
    /// Apply the learned ColorPlus LUT to the rendered SDR panorama.
    #[serde(default)]
    pub color_plus: bool,
    /// Suppress flicker across continuous SDR frames. Independent stills lack history.
    #[serde(default)]
    pub deflicker: bool,
}

impl Default for StitchConfig {
    fn default() -> Self {
        Self {
            optics: OpticalConfig::default(),
            underwater_color: UnderwaterColorOptions::default(),
            calibration_policy: CalibrationPolicy::PreferNewest,
            stabilization: Stabilization::DirectionLock,
            rolling_shutter: RollingShutterCorrection::Auto,
            seam_mode: SeamMode::Fixed,
            seam_blend: SeamBlend::Auto,
            backend: ProcessingBackend::Auto,
            projection: None,
            color_conversion: ColorConversion::Auto,
            color_plus: false,
            deflicker: false,
        }
    }
}

impl StitchConfig {
    /// Uses underwater geometry while keeping restoration opt-in and housing detection available.
    pub fn underwater_photogrammetry(housing: Housing) -> crate::Result<Self> {
        Ok(Self {
            optics: OpticalConfig {
                housing,
                environment: Environment::Underwater,
                ..OpticalConfig::default()
            },
            ..Self::default()
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoTrackInfo {
    pub index: usize,
    pub width: u32,
    pub height: u32,
    pub codec: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MediaInfo {
    pub inputs: Vec<PathBuf>,
    pub camera: CameraModel,
    pub camera_name: Option<String>,
    pub serial: Option<String>,
    pub firmware: Option<String>,
    pub duration: Option<Duration>,
    pub fps: Option<f64>,
    pub video_tracks: Vec<VideoTrackInfo>,
    pub offset_versions: Vec<u8>,
    pub optical_profiles: Vec<String>,
    pub optics: crate::optics::OpticalInspection,
    pub gyro_sample_count: u64,
    pub exposure_sample_count: u64,
    pub trailer: TrailerInfo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrailerInfo {
    /// Absolute start of the trailer, including the `inst` wrapper when present.
    pub offset: u64,
    /// Complete trailer length, including its terminal header and optional wrapper.
    pub size: u64,
    pub version: u8,
    pub record_count: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum FrameSelection {
    Indices(Vec<u64>),
    Timestamps(Vec<Duration>),
    SampledRange {
        start: Duration,
        end: Duration,
        frames_per_second_milli: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ImageFormat {
    Png,
    Jpeg,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageExportOptions {
    pub format: ImageFormat,
    pub quality: u8,
    pub scale_width: Option<u32>,
}

impl Default for ImageExportOptions {
    fn default() -> Self {
        Self {
            format: ImageFormat::Png,
            quality: 95,
            scale_width: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum AudioPolicy {
    #[default]
    Copy,
    Drop,
}

/// Decoder/encoder hardware acceleration policy, independent of stitching.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum MediaAcceleration {
    #[default]
    Auto,
    Software,
    Hardware,
}

/// Bit depth of the stitched HEVC video. Explicit ten-bit export requires
/// native ten-bit input, compatible processing and an available Main 10 encoder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum VideoBitDepth {
    /// Preserve native ten-bit video where supported. Warn on downconversion.
    #[default]
    Auto,
    #[cfg_attr(feature = "cli", value(name = "8"))]
    Eight,
    #[cfg_attr(feature = "cli", value(name = "10"))]
    Ten,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoExportOptions {
    #[serde(default)]
    pub bit_depth: VideoBitDepth,
    pub quality: u8,
    pub audio: AudioPolicy,
    #[serde(default)]
    pub acceleration: MediaAcceleration,
    pub projection: Option<EquirectangularProjection>,
    /// Source-relative start of the exported interval. `None` starts at zero.
    #[serde(default)]
    pub start: Option<Duration>,
    /// Length of the exported interval. `None` exports through end of source.
    #[serde(default)]
    pub duration: Option<Duration>,
}

impl Default for VideoExportOptions {
    fn default() -> Self {
        Self {
            quality: 90,
            bit_depth: VideoBitDepth::Auto,
            audio: AudioPolicy::Copy,
            acceleration: MediaAcceleration::Auto,
            projection: None,
            start: None,
            duration: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportResult {
    /// Distinct export diagnostics, retained even when progress events are dropped.
    #[serde(default)]
    pub warnings: Vec<String>,
    /// Actual encoded precision. Image exports and older serialized reports omit this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_bit_depth: Option<VideoBitDepth>,
    /// Effective optical choices and corrections used by the stitched export.
    pub optics: Option<crate::optics::OpticalResolution>,
    pub outputs: Vec<PathBuf>,
    pub frames_written: u64,
    pub elapsed: Duration,
    /// Backend selection used for every frame in this result.
    pub backend: BackendReport,
}
