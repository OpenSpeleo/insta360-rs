//! Additional capture declarations preserved in the metadata wire inventory.

use super::{
    protobuf_fields, EvoStatusMode, InsvMetadata, ProtobufValue, StitchRecommendation,
    UnknownMetadataValue, VideoBitDepth, VideoColorSpace,
};
use serde::Serialize;

/// One additional declaration from the camera's ExtraMetadata message.
/// Entries retain wire order, including repeated declarations.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CaptureDetail {
    CreationTime(u64),
    FileSize(u64),
    TotalTime(u32),
    GpsByteCount(usize),
    GyroByteCount(usize),
    TriggerSource(CaptureEnum),
    Dimension([i32; 2]),
    FirstGpsTimestamp(i64),
    IsSelfie(bool),
    IsFlowstateOnline(bool),
    ResolutionSize([i32; 2]),
    CameraPosture(CaptureEnum),
    FovType(CaptureEnum),
    Distance(f64),
    Fov(f64),
    GyroType(CaptureEnum),
    FocusSensor(CaptureEnum),
    AudioMode(CaptureEnum),
    ThumbnailType(CaptureEnum),
    SmallThumbnailType(CaptureEnum),
    ThumbnailStitchType(CaptureEnum),
    IsCuttingThumbnail(bool),
    Favorite(bool),
    TotalTimeMs(u32),
    ContinueRecordInfo(ContinueRecordInfo),
    CoolingShellSelectedState(CaptureEnum),
    CoolingShellAlgoState(CaptureEnum),
    AiSwitchState(CaptureEnum),
    WatermarkType(CaptureEnum),
    EvoStatusMode(EvoStatusMode),
    FrameRate(FrameRate),
    TrimStart(u32),
    TrimEnd(u32),
    RecommendedStitch(StitchRecommendation),
    LensAccessoryOffset(String),
    OffsetCalibration(Box<OffsetCalibration>),
    OriginFrameRate(FrameRate),
    FinalFrameRate(FrameRate),
    OffsetV8(String),
    MainVideoBitDepth(VideoBitDepth),
    OptionalVideoBitDepth(VideoBitDepth),
    VideoColorSpace(VideoColorSpace),
    OffsetInfo {
        version: i32,
        offset: String,
    },
    ShootingLut(ShootingLut),
    IsVfrRecord(bool),
    TotalFrames(u32),
    TimeScale(CaptureEnum),
    HdrProcess(CaptureEnum),
    HdrMode(CaptureEnum),
    DropFrameOccurred(bool),
    #[serde(rename = "material_3a_info")]
    Material3A(Material3AInfo),
    UnderwaterMode(CaptureEnum),
    AudioTrackCount(u32),
    AudioTrack(AudioTrackInfo),
    ExtremeLowPowerMode(CaptureEnum),
    LowLightStabilization(CaptureEnum),
    LensModule(CaptureEnum),
    MctfProcess(CaptureEnum),
    TimelapseStorage(CaptureEnum),
    DirectionLock(CaptureEnum),
    Dewarp(CaptureEnum),
    PurpleFringing(CaptureEnum),
    EvMap(CaptureEnum),
    AeState(u32),
    SharpenState(CaptureEnum),
    AeFlicker(CaptureEnum),
    PreRecFranoSec(u32),
    IsAfLens(bool),
    BeautyModeOn(bool),
    BeautySupported(bool),
    RecordStartTimestampMs(i64),
    ScreenOrientation(CaptureEnum),
    RepairedType(CaptureEnum),
    ThumbnailRotation(ThumbnailRotation),
    EisCrop(EisCrop),
}

/// Camera enum number and its descriptor name when recognized by this reader.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct CaptureEnum {
    pub code: i32,
    pub name: Option<&'static str>,
}

impl CaptureEnum {
    fn new(raw: u64, names: &[&'static str]) -> Option<Self> {
        let code = signed32(raw)?;
        Some(Self {
            code,
            name: usize::try_from(code)
                .ok()
                .and_then(|i| names.get(i).copied()),
        })
    }
}

/// One segment declared by the camera. Timestamps retain native units.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct ContinueRecordInfo {
    pub first_frame_timestamp: Option<i64>,
    pub end_frame_timestamp: Option<i64>,
    pub first_gps_timestamp: Option<i64>,
    pub end_gps_timestamp: Option<i64>,
    pub total_frames: Option<i64>,
    pub time_scale: Option<CaptureEnum>,
    pub submedia_type: Option<i32>,
}

impl InsvMetadata {
    /// Ordinary frame-to-camera mapping is unqualified on retimed captures.
    /// Compare rationals exactly, including duplicate declarations. No ratio
    /// is used to synthesize timestamps for slow motion or variable-rate media.
    pub fn requires_rate_mapping(&self) -> bool {
        self.realtime_rate().is_err()
    }

    // The two files can each carry just one of the original and final rates.
    // Seed the same exact comparison with the other lens's declaration.
    pub(super) fn realtime_rate(&self) -> Result<Option<FrameRate>, ()> {
        if self
            .recording_group
            .as_ref()
            .is_some_and(|group| group.capture_type == 17)
        {
            return Err(());
        }
        let mut rate = self
            .companion
            .as_ref()
            .map_or(Ok(None), |other| other.realtime_rate)?;
        for field in &self.unknown_fields {
            use UnknownMetadataValue as V;
            match (field.number, &field.value) {
                (73 | 215, V::Varint(0)) => {}
                (195 | 196, V::LengthDelimited(bytes)) => {
                    let current = frame_rate(bytes).ok_or(())?;
                    if rate.is_some_and(|previous| {
                        u64::from(previous.num) * u64::from(current.den)
                            != u64::from(current.num) * u64::from(previous.den)
                    }) {
                        return Err(());
                    }
                    rate = Some(current);
                }
                (73 | 195 | 196 | 215, _) => return Err(()),
                _ => {}
            }
        }
        Ok(rate)
    }

    /// Interprets supplemental wire fields on demand for inspection and archival.
    /// Malformed declarations remain in `unknown_fields`. The capture settings
    /// do not override stream facts, calibration, or presentation timestamps.
    pub fn capture_details(&self) -> Vec<CaptureDetail> {
        self.unknown_fields
            .iter()
            .filter_map(|field| {
                use CaptureDetail as D;
                use UnknownMetadataValue as V;
                Some(match (field.number, &field.value) {
                    (7, V::Varint(v)) => D::CreationTime(*v),
                    (9, V::Varint(v)) => D::FileSize(*v),
                    (10, V::Varint(v)) => D::TotalTime(u32::try_from(*v).ok()?),
                    (11, V::LengthDelimited(bytes)) => D::GpsByteCount(bytes.len()),
                    (14, V::LengthDelimited(bytes)) => D::GyroByteCount(bytes.len()),
                    (18, V::Varint(v)) => D::TriggerSource(CaptureEnum::new(*v, TRIGGER_SOURCE)?),
                    (19, V::LengthDelimited(bytes)) => D::Dimension(dimensions(bytes)?),
                    (32, V::Varint(v)) => {
                        D::EvoStatusMode(EvoStatusMode::from_raw(u32::try_from(*v).ok()?))
                    }
                    (36, V::Varint(v)) => D::FirstGpsTimestamp(*v as i64),
                    (40, V::Varint(v)) => D::TotalFrames(u32::try_from(*v).ok()?),
                    (41, V::Varint(v)) => D::IsSelfie(*v != 0),
                    (42, V::Varint(v)) => D::IsFlowstateOnline(*v != 0),
                    (44, V::LengthDelimited(bytes)) => D::ResolutionSize(dimensions(bytes)?),
                    (46, V::Varint(v)) => D::CameraPosture(CaptureEnum::new(*v, CAMERA_POSTURE)?),
                    (47, V::Varint(v)) => D::FovType(CaptureEnum::new(*v, FOV_TYPE)?),
                    (48 | 49, V::Fixed64(bits)) => {
                        let value = f64::from_bits(*bits);
                        if !value.is_finite() {
                            return None;
                        }
                        if field.number == 48 {
                            D::Distance(value)
                        } else {
                            D::Fov(value)
                        }
                    }
                    (51, V::Varint(v)) => D::GyroType(CaptureEnum::new(*v, GYRO_TYPE)?),
                    (57, V::Varint(v)) => D::FocusSensor(CaptureEnum::new(*v, SENSOR_DEVICE)?),
                    (61, V::Varint(v)) => D::AudioMode(CaptureEnum::new(*v, AUDIO_MODE)?),
                    (73, V::Varint(v)) => D::TimeScale(CaptureEnum::new(*v, TIME_SCALE)?),
                    (74, V::Varint(v)) => D::HdrProcess(CaptureEnum::new(*v, HDR_PROCESS)?),
                    (75, V::Varint(v)) => D::ThumbnailType(CaptureEnum::new(*v, THUMBNAIL_TYPE)?),
                    (78, V::LengthDelimited(bytes)) => D::FrameRate(frame_rate(bytes)?),
                    (81, V::Varint(v)) => {
                        D::ThumbnailStitchType(CaptureEnum::new(*v, THUMBNAIL_STITCH_TYPE)?)
                    }
                    (84, V::Varint(v)) => D::IsCuttingThumbnail(*v != 0),
                    (89, V::Varint(v)) => D::Favorite(*v != 0),
                    (93, V::Varint(v)) => D::TotalTimeMs(u32::try_from(*v).ok()?),
                    (97, V::Varint(v)) => D::HdrMode(CaptureEnum::new(*v, HDR_MODE)?),
                    (98, V::LengthDelimited(bytes)) => D::ContinueRecordInfo(continuation(bytes)?),
                    (99, V::Varint(v)) => D::DropFrameOccurred(*v != 0),
                    (105, V::Varint(v)) => {
                        D::CoolingShellSelectedState(CaptureEnum::new(*v, COOLING_SELECTED)?)
                    }
                    (106, V::Varint(v)) => {
                        D::CoolingShellAlgoState(CaptureEnum::new(*v, COOLING_DETECTED)?)
                    }
                    (107, V::Varint(v)) => D::AiSwitchState(CaptureEnum::new(*v, AI_SWITCH)?),
                    (109, V::LengthDelimited(bytes)) => {
                        D::Material3A(Material3AInfo::parse(bytes)?)
                    }
                    (118, V::Varint(v)) => {
                        D::UnderwaterMode(CaptureEnum::new(*v, UNDERWATER_MODE)?)
                    }
                    (119, V::Varint(v)) => D::WatermarkType(CaptureEnum::new(*v, WATERMARK)?),
                    (120, V::Varint(v)) => D::AudioTrackCount(u32::try_from(*v).ok()?),
                    (121, V::LengthDelimited(bytes)) => {
                        D::AudioTrack(AudioTrackInfo::parse(bytes)?)
                    }
                    (123, V::Varint(v)) => {
                        D::ExtremeLowPowerMode(CaptureEnum::new(*v, EXTREME_LOW_POWER_MODE)?)
                    }
                    (124, V::Varint(v)) => {
                        D::LowLightStabilization(CaptureEnum::new(*v, LOW_LIGHT_STABILIZATION)?)
                    }
                    (126, V::Varint(v)) => D::LensModule(CaptureEnum::new(*v, LENS_MODULE)?),
                    (149, V::Varint(v)) => D::MctfProcess(CaptureEnum::new(*v, MCTF_PROCESS)?),
                    (150, V::Varint(v)) => {
                        D::TimelapseStorage(CaptureEnum::new(*v, TIMELAPSE_STORAGE)?)
                    }
                    (151, V::Varint(v)) => D::DirectionLock(CaptureEnum::new(*v, DIRECTION_LOCK)?),
                    (152, V::Varint(v)) => D::Dewarp(CaptureEnum::new(*v, DEWARP)?),
                    (154, V::Varint(v)) => D::TrimStart(u32::try_from(*v).ok()?),
                    (155, V::Varint(v)) => D::TrimEnd(u32::try_from(*v).ok()?),
                    (156, V::Varint(v)) => {
                        D::PurpleFringing(CaptureEnum::new(*v, PURPLE_FRINGING)?)
                    }
                    (157, V::Varint(v)) => D::RecommendedStitch(StitchRecommendation::from_raw(
                        u32::try_from(*v).ok()?,
                    )),
                    (161, V::Varint(v)) => D::EvMap(CaptureEnum::new(*v, EV_MAP)?),
                    (162, V::Varint(v)) => D::AeState(u32::try_from(*v).ok()?),
                    (163, V::Varint(v)) => D::SharpenState(CaptureEnum::new(*v, SHARPEN_STATE)?),
                    (164, V::Varint(v)) => D::AeFlicker(CaptureEnum::new(*v, AE_FLICKER)?),
                    (172, V::Varint(v)) => D::PreRecFranoSec(u32::try_from(*v).ok()?),
                    (176, V::Varint(v)) => D::IsAfLens(*v != 0),
                    (180, V::Varint(v)) => D::BeautyModeOn(*v != 0),
                    (184, V::Varint(v)) => D::BeautySupported(*v != 0),
                    (185, V::Varint(v)) => D::RecordStartTimestampMs(*v as i64),
                    (187, V::LengthDelimited(bytes)) => {
                        D::LensAccessoryOffset(super::utf8_value(bytes)?)
                    }
                    (188, V::Varint(v)) => {
                        D::ScreenOrientation(CaptureEnum::new(*v, SCREEN_ORIENTATION)?)
                    }
                    (192, V::LengthDelimited(bytes)) => {
                        D::OffsetCalibration(Box::new(offset_calibration(bytes)?))
                    }
                    (195, V::LengthDelimited(bytes)) => D::OriginFrameRate(frame_rate(bytes)?),
                    (196, V::LengthDelimited(bytes)) => D::FinalFrameRate(frame_rate(bytes)?),
                    (197, V::LengthDelimited(bytes)) => D::OffsetV8(super::utf8_value(bytes)?),
                    (199, V::Varint(v)) => D::RepairedType(CaptureEnum::new(*v, REPAIRED_TYPE)?),
                    (203, V::Varint(v)) => {
                        D::MainVideoBitDepth(VideoBitDepth::from_raw(u32::try_from(*v).ok()?))
                    }
                    (204, V::Varint(v)) => {
                        D::OptionalVideoBitDepth(VideoBitDepth::from_raw(u32::try_from(*v).ok()?))
                    }
                    (205, V::Varint(v)) => {
                        D::VideoColorSpace(VideoColorSpace::from_raw(u32::try_from(*v).ok()?))
                    }
                    (206, V::LengthDelimited(bytes)) => offset_info(bytes)?,
                    (212, V::LengthDelimited(bytes)) => D::ShootingLut(shooting_lut(bytes)?),
                    (213, V::LengthDelimited(bytes)) => {
                        D::ThumbnailRotation(ThumbnailRotation::parse(bytes)?)
                    }
                    (215, V::Varint(v)) => D::IsVfrRecord(*v != 0),
                    (221, V::Varint(v)) => {
                        D::SmallThumbnailType(CaptureEnum::new(*v, THUMBNAIL_TYPE)?)
                    }
                    (222, V::LengthDelimited(bytes)) => D::EisCrop(eis_crop(bytes)?),
                    _ => return None,
                })
            })
            .collect()
    }
}

/// Values stored by the camera, without interpreting units or selecting an exposure clock.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Material3AInfo {
    pub ev: Option<f32>,
    pub white_balance: Option<u32>,
    pub iso: Option<u32>,
    pub shutter: Option<f32>,
    /// X5 can supply a non-finite shutter. Keep the original bits in the wire
    /// inventory and distinguish an unusable reading from an absent field.
    pub nonfinite_shutter: bool,
}

impl Material3AInfo {
    fn parse(bytes: &[u8]) -> Option<Self> {
        let mut result = Self::default();
        for field in protobuf_fields(bytes).ok()? {
            match (field.number, field.value) {
                (1, ProtobufValue::Fixed32(bits)) => {
                    let ev = f32::from_bits(bits);
                    if !ev.is_finite() {
                        return None;
                    }
                    result.ev = Some(ev);
                }
                (2, ProtobufValue::Varint(v)) => {
                    result.white_balance = Some(u32::try_from(v).ok()?)
                }
                (3, ProtobufValue::Varint(v)) => result.iso = Some(u32::try_from(v).ok()?),
                (4, ProtobufValue::Fixed32(bits)) => {
                    let value = f32::from_bits(bits);
                    result.nonfinite_shutter = !value.is_finite();
                    result.shutter = value.is_finite().then_some(value);
                }
                (1..=4, _) => return None,
                _ => {}
            }
        }
        (result != Self::default()).then_some(result)
    }
}

/// One declared audio track. Actual stream selection and timing use the container.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct AudioTrackInfo {
    pub volume: Option<i32>,
    pub delay_time: Option<i32>,
    pub channel_mode: Option<CaptureEnum>,
    pub focus_mode: Option<CaptureEnum>,
}

impl AudioTrackInfo {
    fn parse(bytes: &[u8]) -> Option<Self> {
        let mut track = Self::default();
        for field in protobuf_fields(bytes).ok()? {
            match (field.number, field.value) {
                (1, ProtobufValue::Varint(v)) => track.volume = Some(signed32(v)?),
                (2, ProtobufValue::Varint(v)) => track.delay_time = Some(signed32(v)?),
                (3, ProtobufValue::Varint(v)) => {
                    track.channel_mode = Some(CaptureEnum::new(v, AUDIO_CHANNEL_MODE)?)
                }
                (4, ProtobufValue::Varint(v)) => {
                    track.focus_mode = Some(CaptureEnum::new(v, AUDIO_FOCUS_MODE)?)
                }
                (1..=4, _) => return None,
                _ => {}
            }
        }
        Some(track)
    }
}

/// Thumbnail-only rotations in recorded w,x,y,z order. They do not apply to video.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ThumbnailRotation {
    pub still: Option<[f32; 4]>,
    pub hero_offset: Option<[f32; 4]>,
    pub timestamp: Option<i64>,
}

impl ThumbnailRotation {
    fn parse(bytes: &[u8]) -> Option<Self> {
        let mut result = Self::default();
        for field in protobuf_fields(bytes).ok()? {
            match (field.number, field.value) {
                (1, ProtobufValue::Bytes(raw)) => result.still = Some(Self::quaternion(raw)?),
                (2, ProtobufValue::Bytes(raw)) => result.hero_offset = Some(Self::quaternion(raw)?),
                (3, ProtobufValue::Varint(v)) => result.timestamp = Some(v as i64),
                (1..=3, _) => return None,
                _ => {}
            }
        }
        (result != Self::default()).then_some(result)
    }

    fn quaternion(bytes: &[u8]) -> Option<[f32; 4]> {
        let mut values = [None; 4];
        for field in protobuf_fields(bytes).ok()? {
            if !(1..=4).contains(&field.number) {
                continue;
            }
            let ProtobufValue::Fixed32(bits) = field.value else {
                return None;
            };
            let value = f32::from_bits(bits);
            if !value.is_finite() {
                return None;
            }
            values[field.number as usize - 1] = Some(value);
        }
        let [w, x, y, z] = values;
        Some([w?, x?, y?, z?])
    }
}

/// Positive rational from a capture declaration. Media timestamps remain authoritative.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct FrameRate {
    pub num: u32,
    pub den: u32,
}

fn frame_rate(bytes: &[u8]) -> Option<FrameRate> {
    let mut parts = [0; 2];
    for field in protobuf_fields(bytes).ok()? {
        if matches!(field.number, 1 | 2) {
            let ProtobufValue::Varint(raw) = field.value else {
                return None;
            };
            let slot = &mut parts[field.number as usize - 1];
            let value = u32::try_from(raw).ok()?;
            if value == 0 || (*slot != 0 && *slot != value) {
                return None;
            }
            *slot = value;
        }
    }
    let [num, den] = parts;
    (num > 0 && den > 0).then_some(FrameRate { num, den })
}

/// Distinct vendor calibration strings, never implicitly promoted to render offsets.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct OffsetCalibration {
    pub v3_dual: Option<String>,
    pub v3_cam0: Option<String>,
    pub v3_cam1: Option<String>,
    pub v3_cam0_refined: Option<String>,
    pub v3_cam1_refined: Option<String>,
    pub v7_cam0_refined: Option<String>,
    pub v7_cam1_refined: Option<String>,
    pub v3_dual_refined: Option<String>,
    pub v7_dual_refined: Option<String>,
}

fn offset_calibration(bytes: &[u8]) -> Option<OffsetCalibration> {
    let mut c = OffsetCalibration::default();
    let mut found = false;
    for f in protobuf_fields(bytes).ok()? {
        let target = match f.number {
            1 => &mut c.v3_dual,
            2 => &mut c.v3_cam0,
            3 => &mut c.v3_cam1,
            4 => &mut c.v3_cam0_refined,
            5 => &mut c.v3_cam1_refined,
            6 => &mut c.v7_cam0_refined,
            7 => &mut c.v7_cam1_refined,
            8 => &mut c.v3_dual_refined,
            9 => &mut c.v7_dual_refined,
            _ => continue,
        };
        let ProtobufValue::Bytes(raw) = f.value else {
            return None;
        };
        *target = Some(super::utf8_value(raw)?);
        found = true;
    }
    found.then_some(c)
}

fn offset_info(bytes: &[u8]) -> Option<CaptureDetail> {
    let (mut version, mut offset) = (None, None);
    for f in protobuf_fields(bytes).ok()? {
        match (f.number, f.value) {
            (1, ProtobufValue::Varint(raw)) => version = Some(signed32(raw)?),
            (2, ProtobufValue::Bytes(raw)) => offset = Some(super::utf8_value(raw)?),
            (1 | 2, _) => return None,
            _ => (),
        }
    }
    Some(CaptureDetail::OffsetInfo {
        version: version?,
        offset: offset?,
    })
}

/// Shooting parameters are descriptive and cannot select an arbitrary external LUT.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ShootingLut {
    pub contrast_level: Option<u32>,
    pub saturation_level: Option<u32>,
    pub sharpness_level: Option<CaptureEnum>,
    pub metering_mode: Option<CaptureEnum>,
    pub focus_mode: Option<CaptureEnum>,
    pub fovc_flag: Option<CaptureEnum>,
    pub lut_type: Option<String>,
    pub level: Option<u32>,
}

fn shooting_lut(bytes: &[u8]) -> Option<ShootingLut> {
    let mut lut = ShootingLut::default();
    for f in protobuf_fields(bytes).ok()? {
        match (f.number, f.value) {
            (1, ProtobufValue::Varint(raw)) => lut.contrast_level = Some(u32::try_from(raw).ok()?),
            (2, ProtobufValue::Varint(raw)) => {
                lut.saturation_level = Some(u32::try_from(raw).ok()?)
            }
            (3, ProtobufValue::Varint(raw)) => {
                lut.sharpness_level = Some(CaptureEnum::new(raw, SHARPNESS_LEVEL)?)
            }
            (4, ProtobufValue::Varint(raw)) => {
                lut.metering_mode = Some(CaptureEnum::new(raw, METERING_MODE)?)
            }
            (5, ProtobufValue::Varint(raw)) => {
                lut.focus_mode = Some(CaptureEnum::new(raw, FOCUS_MODE)?)
            }
            (6, ProtobufValue::Varint(raw)) => {
                lut.fovc_flag = Some(CaptureEnum::new(raw, FOVC_FLAG)?)
            }
            (7, ProtobufValue::Bytes(raw)) => lut.lut_type = Some(super::utf8_value(raw)?),
            // Field 8 is validated across all messages by parse_recorded_color_mode.
            (9, ProtobufValue::Varint(raw)) => lut.level = Some(u32::try_from(raw).ok()?),
            (1..=7 | 9, _) => return None,
            _ => (),
        }
    }
    (lut != ShootingLut::default()).then_some(lut)
}

const SHARPNESS_LEVEL: &[&str] = &[
    "SHARPNESS_LEVEL_UNKNOWN",
    "SHARPNESS_LEVEL_LOW",
    "SHARPNESS_LEVEL_MEDIUM",
    "SHARPNESS_LEVEL_HIGH",
];
const METERING_MODE: &[&str] = &[
    "METERING_MODE_UNKNOWN",
    "METERING_MODE_AVERAGE",
    "METERING_MODE_FACE",
];
const FOCUS_MODE: &[&str] = &[
    "FOCUS_MODE_UNKNOWN",
    "FOCUS_MODE_MANUAL",
    "FOCUS_MODE_SINGLE_AUTO",
    "FOCUS_MODE_MACRO",
    "FOCUS_MODE_CAF_VIDEO",
    "FOCUS_MODE_CAF_PICTURE",
    "FOCUS_MODE_EDOF",
    "FOCUS_MODE_SHOW",
];
const FOVC_FLAG: &[&str] = &["FOVC_FLAG_UNKNOWN", "FOVC_FLAG_DISABLE", "FOVC_FLAG_ENABLE"];

/// Electronic stabilization crop declaration. This is independent of the tag-27 sensor crop.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct EisCrop {
    pub height: Option<f32>,
    pub width: Option<f32>,
    pub shift_x: Option<f32>,
    pub shift_y: Option<f32>,
    pub valid: Option<u32>,
}

fn eis_crop(bytes: &[u8]) -> Option<EisCrop> {
    let mut crop = EisCrop::default();
    for f in protobuf_fields(bytes).ok()? {
        let target = match f.number {
            1 => &mut crop.height,
            2 => &mut crop.width,
            3 => &mut crop.shift_x,
            4 => &mut crop.shift_y,
            5 => {
                let ProtobufValue::Varint(raw) = f.value else {
                    return None;
                };
                crop.valid = Some(u32::try_from(raw).ok()?);
                continue;
            }
            _ => continue,
        };
        let ProtobufValue::Fixed32(bits) = f.value else {
            return None;
        };
        let v = f32::from_bits(bits);
        if !v.is_finite() {
            return None;
        }
        *target = Some(v);
    }
    (crop != EisCrop::default()).then_some(crop)
}

pub(super) fn signed32(value: u64) -> Option<i32> {
    u32::try_from(value)
        .map(|n| n as i32)
        .ok()
        .or_else(|| i32::try_from(value as i64).ok())
}

fn dimensions(bytes: &[u8]) -> Option<[i32; 2]> {
    let mut result = [None; 2];
    for field in protobuf_fields(bytes).ok()? {
        if matches!(field.number, 1 | 2) {
            let ProtobufValue::Varint(value) = field.value else {
                return None;
            };
            result[field.number as usize - 1] = Some(signed32(value)?);
        }
    }
    let [Some(x), Some(y)] = result else {
        return None;
    };
    (x > 0 && y > 0).then_some([x, y])
}

fn continuation(bytes: &[u8]) -> Option<ContinueRecordInfo> {
    let mut record = ContinueRecordInfo::default();
    for field in protobuf_fields(bytes).ok()? {
        if !(1..=7).contains(&field.number) {
            continue;
        }
        let ProtobufValue::Varint(raw) = field.value else {
            return None;
        };
        match field.number {
            1 => record.first_frame_timestamp = Some(raw as i64),
            2 => record.end_frame_timestamp = Some(raw as i64),
            3 => record.first_gps_timestamp = Some(raw as i64),
            4 => record.end_gps_timestamp = Some(raw as i64),
            5 => record.total_frames = Some(raw as i64),
            6 => record.time_scale = Some(CaptureEnum::new(raw, TIME_SCALE)?),
            7 => record.submedia_type = Some(signed32(raw)?),
            _ => unreachable!(),
        }
    }
    Some(record)
}

// Wire enum names from the ExtraMetadata FileDescriptorProto.
const AUDIO_CHANNEL_MODE: &[&str] = &[
    "AUDIO_CHANNEL_MODE_UNKNOWN",
    "AUDIO_CHANNEL_MODE_MONO",
    "AUDIO_CHANNEL_MODE_DUAL",
    "AUDIO_CHANNEL_MODE_STEREO",
];
const AUDIO_FOCUS_MODE: &[&str] = &[
    "AUDIO_FOCUS_MODE_UNKNOWN",
    "AUDIO_FOCUS_MODE_OMNIDIRECTIONAL",
    "AUDIO_FOCUS_MODE_FORWARD",
    "AUDIO_FOCUS_MODE_BACKWARD",
    "AUDIO_FOCUS_MODE_FORWARD_BACKWARD",
];
const HDR_PROCESS: &[&str] = &[
    "HDR_PROCESS_EXTERNAL",
    "HDR_PROCESS_INNER",
    "NO_HDR",
    "HDR_PROCESS_EXTERNAL_VERSION2",
];
const HDR_MODE: &[&str] = &["HDR_MODE_UNKNOW", "HDR_MODE_OFF", "HDR_MODE_ON"];
const UNDERWATER_MODE: &[&str] = &[
    "UNDER_WATER_MODE_UNKNOW",
    "UNDER_WATER_MODE_OFF",
    "UNDER_WATER_MODE_ON",
];
const EXTREME_LOW_POWER_MODE: &[&str] = &[
    "EXTREME_LOWPOAER_MODE_UNKNOW",
    "EXTREME_LOWPOAER_MODE_OFF",
    "EXTREME_LOWPOAER_MODE_ON",
];
const LOW_LIGHT_STABILIZATION: &[&str] = &[
    "LOWLIGHT_STABILIZATION_MODE_UNKNOW",
    "LOWLIGHT_STABILIZATION_MODE_JITTER_BLUR_REDUTION",
    "LOWLIGHT_STABILIZATION_MODE_ANTI_FLICKER",
];
const LENS_MODULE: &[&str] = &[
    "LENS_MODULE_UNKOWN",
    "LENS_MODULE_SHUNYU",
    "LENS_MODULE_HONGJING",
];
const MCTF_PROCESS: &[&str] = &[
    "MCTF_PROCESS_TYPE_UNKNOW",
    "MCTF_PROCESS_TYPE_OFF",
    "MCTF_PROCESS_TYPE_AMBA",
    "MCTF_PROCESS_TYPE_INSTA",
    "MCTF_PROCESS_TYPE_PUREVIDEO",
    "MCTF_PROCESS_TYPE_AMBA_INSTA",
    "MCTF_PROCESS_TYPE_EXTERNAL",
];
const TIMELAPSE_STORAGE: &[&str] = &[
    "TIMELAPS_STORAGE_TYPE_UNKNOW",
    "TIMELAPS_STORAGE_TYPE_GYRO",
    "TIMELAPS_STORAGE_TYPE_QUATERNION",
];
const DIRECTION_LOCK: &[&str] = &[
    "DIRECTION_LOCK_TYPE_UNKNOW",
    "DIRECTION_LOCK_TYPE_OFF",
    "DIRECTION_LOCK_TYPE_PANOFPVON",
];
const DEWARP: &[&str] = &["DEWARP_TYPE_UNKNOWN", "DEWARP_TYPE_OFF", "DEWARP_TYPE_ON"];
const PURPLE_FRINGING: &[&str] = &[
    "REMOVR_PURPLE_FRINGING_NOT_SUPPORT",
    "REMOVR_PURPLE_FRINGING_INNER",
    "REMOVR_PURPLE_FRINGING_EXTERNAL",
];
const EV_MAP: &[&str] = &["EVMAP_LEVEL_OFF", "EVMAP_LEVEL_LOW", "EVMAP_LEVEL_HIGH"];
const SHARPEN_STATE: &[&str] = &["SHARPEN_EXTERNAL_OFF", "SHARPEN_EXTERNAL_ON"];
const AE_FLICKER: &[&str] = &[
    "AEFLICKER_TYPE_UNCOMPLETE",
    "AEFLICKER_TYPE_NONE",
    "AEFLICKER_TYPE_UNKNOW",
    "AEFLICKER_TYPE_50HZ",
    "AEFLICKER_TYPE_60HZ",
];
const SCREEN_ORIENTATION: &[&str] = &["CAM_SCREEN_UNKNOWN", "CAM_SCREEN_VERTI", "CAM_SCREEN_HORIZ"];
const REPAIRED_TYPE: &[&str] = &["UNKNOWN", "FILE_REPAIRED_ASSIST"];
const TRIGGER_SOURCE: &[&str] = &[
    "Unknown",
    "CameraButton",
    "RemoteControl",
    "USB",
    "BtRemote",
];
const CAMERA_POSTURE: &[&str] = &[
    "CAMERA_ROTATE_0",
    "CAMERA_ROTATE_90",
    "CAMERA_ROTATE_180",
    "CAMERA_ROTATE_270",
];
const FOV_TYPE: &[&str] = &[
    "FOV_TYPE_UNKNOWN",
    "FOV_TYPE_WIDE",
    "FOV_TYPE_LINEAR",
    "FOV_TYPE_ULTRAWIDE",
    "FOV_TYPE_NARROW",
    "FOV_TYPE_POV",
    "FOV_TYPE_LINEARPLUS",
    "FOV_TYPE_LINEARHORIZON",
    "FOV_TYPE_FPV",
    "FOV_TYPE_SUPER",
    "FOV_TYPE_TINYPLANET",
    "FOV_TYPE_INFINITYWIDE",
    "FOV_TYPE_360LINEARHORIZON",
    "FOV_TYPE_MAX_VIEW",
    "FOV_TYPE_DEWARP",
    "FOV_TYPE_MEGA",
    "FOV_TYPE_BULLTETIME",
    "FOV_TYPE_MOSQUITO",
    "FOV_TYPE_SUPER_MICRO",
    "FOV_TYPE_UNDERWATER",
    "FOV_TYPE_NUM",
];
const GYRO_TYPE: &[&str] = &["INSDEV_IMU_TYPE_20948", "INSDEV_IMU_TYPE_40609"];
const SENSOR_DEVICE: &[&str] = &[
    "SENSOR_DEVICE_UNKNOWN",
    "SENSOR_DEVICE_FRONT",
    "SENSOR_DEVICE_REAR",
    "SENSOR_DEVICE_ALL",
];
const AUDIO_MODE: &[&str] = &[
    "AUDIO_MODE_UNKNOWN",
    "AUDIO_MODE_FOCUS",
    "AUDIO_MODE_WINDREDUCTION",
    "AUDIO_MODE_360",
    "AUDIO_MODE_STEREO",
    "AUDIO_MODE_EXTMICDEV",
    "AUDIO_MODE_AIRPODDEV",
    "AUDIO_MODE_INSALGO_FOCUS",
    "AUDIO_MODE_ADAPTIVE_DENOISE",
    "AUDIO_MODE_AI_WINDREDUCTION",
    "AUDIO_MODE_AMBISONIC",
    "AUDIO_MODE_SPEECH_ENHANCE",
    "AUDIO_MODE_AIRPODDEV_FOCUS",
    "AUDIO_MODE_AIRPODDEV_WINDREDUCTION",
    "AUDIO_MODE_AIRPODDEV_STEREO",
    "AUDIO_MODE_AIRPODDEV_EXTMICDEV",
    "AUDIO_MODE_AIRPODDEV_AI_WINDREDUCTION",
    "AUDIO_MODE_AIRPODDEV_TRADITION_WINDREDUCTION",
    "AUDIO_MODE_AIRPODDEV_SPEECH_ENHANCE",
    "AUDIO_MODE_AIRPODDEV_SPEECH_AMBISONIC",
    "AUDIO_MODE_AI_WINDREDUCTION_INNER",
    "AUDIO_MODE_SPEECH_ENHANCE_INNER",
    "AUDIO_MODE_AIRPODDEV_AI_WINDREDUCTION_INNER",
    "AUDIO_MODE_AIRPODDEV_SPEECH_ENHANCE_INNER",
    "AUDIO_MODE_HIFI",
    "AUDIO_MODE_ENGINE_SOUND_ENHANCE",
    "AUDIO_MODE_MULTIMODAL",
    "AUDIO_MODE_CONCERT",
];
const TIME_SCALE: &[&str] = &[
    "TIMESCALE_1X",
    "TIMESCALE_4X",
    "TIMESCALE_8X",
    "TIMESCALE_1_4X",
    "TIMESCALE_1_8X",
];
const THUMBNAIL_TYPE: &[&str] = &[
    "THUMBNAIL_TYPE_UNKNOWN",
    "THUMBNAIL_TYPE_YUV",
    "THUMBNAIL_TYPE_JPEG",
    "THUMBNAIL_TYPE_H264",
    "THUMBNAIL_TYPE_H265",
];
const THUMBNAIL_STITCH_TYPE: &[&str] = &[
    "THUMBNAIL_STITCH_TYPE_UNKNOWN",
    "THUMBNAIL_STITCH_TYPE_ORIGINAL",
    "THUMBNAIL_STITCH_TYPE_STITCHED",
];
const COOLING_SELECTED: &[&str] = &[
    "SELECTED_UNKNOW",
    "SELECTED_AUTO",
    "SELECTED_ON",
    "SELECTED_OFF",
];
const COOLING_DETECTED: &[&str] = &["ALGO_NONE", "ALGO_ON", "ALGO_OFF"];
const AI_SWITCH: &[&str] = &["AI_SWITCH_UNKNOW", "AI_SWITCH_OFF", "AI_SWITCH_ON"];
const WATERMARK: &[&str] = &[
    "WATER_MARK_TYPE_UNKNOW",
    "WATER_MARK_TYPE_OFF",
    "WATER_MARK_TYPE_ON",
    "WATER_MARK_TYPE_PANO_ON",
    "WATER_MARK_TYPE_EIS_ON",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_malformed_unknown_and_repeated_wire_values() {
        // Duplicate trigger source; unknown enum; malformed then valid
        // nested dimensions; wrong wire type for duration; nested extension.
        let raw = [
            0x90, 1, 1, 0x90, 1, 99, 0x9a, 1, 1, 0x80, 0x9a, 1, 7, 8, 2, 16, 3, 0xe0, 6, 1, 0x52,
            0, 0x92, 6, 4, 40, 5, 64, 1, 0x92, 6, 2, 40, 8,
        ];
        let metadata = super::super::parse_metadata(&raw).unwrap();
        assert_eq!(metadata.unknown_fields.len(), 7);
        let details = metadata.capture_details();
        assert!(matches!(&details[..], [
            CaptureDetail::TriggerSource(CaptureEnum { code: 1, name: Some("CameraButton") }),
            CaptureDetail::TriggerSource(CaptureEnum { code: 99, name: None }),
            CaptureDetail::Dimension([2,3]),
            CaptureDetail::ContinueRecordInfo(a),
            CaptureDetail::ContinueRecordInfo(b)
        ] if a.total_frames == Some(5) && b.total_frames == Some(8) && a.time_scale.is_none()));
    }
}
