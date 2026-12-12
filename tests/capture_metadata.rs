#[path = "common/recording_corpus.rs"]
mod recording_corpus;

use std::fs::File;

use insta360_rs::{container::CaptureDetail, InsvReader};
use serde_json::{json, Value};

#[test]
#[ignore = "real camera qualification"]
fn lfs_x4_identifies_all_supplemental_capture_declarations() {
    let path = recording_corpus::recording_path("x4");
    let metadata = InsvReader::new(File::open(path).unwrap())
        .unwrap()
        .metadata()
        .unwrap();
    let details = metadata.capture_details();
    let mut by_name = serde_json::Map::new();
    for detail in &details {
        let value = serde_json::to_value(detail).unwrap();
        let (key, field) = value.as_object().unwrap().iter().next().unwrap();
        assert!(by_name.insert(key.clone(), field.clone()).is_none());
    }
    let enumeration = |code, name: &str| json!({ "code": code, "name": name });
    // Descriptor interpretations with numeric expectations from independent
    // varint/fixed64 inspection of the fixture's metadata record.
    let expected = json!({
        "creation_time": 20250727171747_u64,
        "file_size": 171740027,
        "total_time": 17,
        "gps_byte_count": 24,
        "gyro_byte_count": 0,
        "trigger_source": enumeration(1, "CameraButton"),
        "dimension": [2880,2880],
        "first_gps_timestamp": 1753629467318_i64,
        "is_selfie": false,
        "is_flowstate_online": false,
        "resolution_size": [2880,2880],
        "camera_posture": enumeration(0,"CAMERA_ROTATE_0"),
        "fov_type": enumeration(14, "FOV_TYPE_DEWARP"),
        "distance": 0.15,
        "fov": 70.11460876464844,
        "gyro_type": enumeration(1,"INSDEV_IMU_TYPE_40609"),
        "focus_sensor": enumeration(3,"SENSOR_DEVICE_ALL"),
        "audio_mode": enumeration(8,"AUDIO_MODE_ADAPTIVE_DENOISE"),
        "thumbnail_type": enumeration(1,"THUMBNAIL_TYPE_YUV"),
        "thumbnail_stitch_type": enumeration(2,"THUMBNAIL_STITCH_TYPE_STITCHED"),
        "is_cutting_thumbnail": true,
        "favorite": false,
        "total_time_ms": 17283,
        "continue_record_info": {
            "first_frame_timestamp":2353962,
            "end_frame_timestamp":19620628,
            "first_gps_timestamp":1753629467477_i64,
            "end_gps_timestamp":1753629484743_i64,
            "total_frames":518,
            "time_scale":enumeration(0,"TIMESCALE_1X"),
            "submedia_type":0,
        },
        "cooling_shell_selected_state": enumeration(1, "SELECTED_AUTO"),
        "cooling_shell_algo_state": enumeration(2, "ALGO_OFF"),
        "ai_switch_state": enumeration(1, "AI_SWITCH_OFF"),
        "watermark_type": enumeration(1, "WATER_MARK_TYPE_OFF"),
    });
    assert_eq!(Value::Object(by_name), expected);
    assert!(matches!(details[0], CaptureDetail::CreationTime(_)));
}
