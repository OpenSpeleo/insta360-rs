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
    OffsetInfo { version: i32, offset: String },
    ShootingLut(ShootingLut),
    IsVfrRecord(bool),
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
                    (36, V::Varint(v)) => D::FirstGpsTimestamp(*v as i64),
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
                    (75, V::Varint(v)) => D::ThumbnailType(CaptureEnum::new(*v, THUMBNAIL_TYPE)?),
                    (81, V::Varint(v)) => {
                        D::ThumbnailStitchType(CaptureEnum::new(*v, THUMBNAIL_STITCH_TYPE)?)
                    }
                    (84, V::Varint(v)) => D::IsCuttingThumbnail(*v != 0),
                    (89, V::Varint(v)) => D::Favorite(*v != 0),
                    (93, V::Varint(v)) => D::TotalTimeMs(u32::try_from(*v).ok()?),
                    (98, V::LengthDelimited(bytes)) => D::ContinueRecordInfo(continuation(bytes)?),
                    (105, V::Varint(v)) => {
                        D::CoolingShellSelectedState(CaptureEnum::new(*v, COOLING_SELECTED)?)
                    }
                    (106, V::Varint(v)) => {
                        D::CoolingShellAlgoState(CaptureEnum::new(*v, COOLING_DETECTED)?)
                    }
                    (107, V::Varint(v)) => D::AiSwitchState(CaptureEnum::new(*v, AI_SWITCH)?),
                    (119, V::Varint(v)) => D::WatermarkType(CaptureEnum::new(*v, WATERMARK)?),
                    (32, V::Varint(v)) => {
                        D::EvoStatusMode(EvoStatusMode::from_raw(u32::try_from(*v).ok()?))
                    }
                    (78, V::LengthDelimited(bytes)) => D::FrameRate(frame_rate(bytes)?),
                    (154, V::Varint(v)) => D::TrimStart(u32::try_from(*v).ok()?),
                    (155, V::Varint(v)) => D::TrimEnd(u32::try_from(*v).ok()?),
                    (157, V::Varint(v)) => D::RecommendedStitch(StitchRecommendation::from_raw(
                        u32::try_from(*v).ok()?,
                    )),
                    (187, V::LengthDelimited(bytes)) => {
                        D::LensAccessoryOffset(super::utf8_value(bytes)?)
                    }
                    (192, V::LengthDelimited(bytes)) => {
                        D::OffsetCalibration(Box::new(offset_calibration(bytes)?))
                    }
                    (195, V::LengthDelimited(bytes)) => D::OriginFrameRate(frame_rate(bytes)?),
                    (196, V::LengthDelimited(bytes)) => D::FinalFrameRate(frame_rate(bytes)?),
                    (197, V::LengthDelimited(bytes)) => D::OffsetV8(super::utf8_value(bytes)?),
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
            parts[field.number as usize - 1] = u32::try_from(raw).ok()?;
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
    pub lut_type: Option<String>,
    pub level: Option<u32>,
}

fn shooting_lut(bytes: &[u8]) -> Option<ShootingLut> {
    let mut lut = ShootingLut::default();
    for f in protobuf_fields(bytes).ok()? {
        match (f.number, f.value) {
            (7, ProtobufValue::Bytes(raw)) => lut.lut_type = Some(super::utf8_value(raw)?),
            (9, ProtobufValue::Varint(raw)) => lut.level = Some(u32::try_from(raw).ok()?),
            (7 | 9, _) => return None,
            _ => (),
        }
    }
    (lut.lut_type.is_some() || lut.level.is_some()).then_some(lut)
}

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
