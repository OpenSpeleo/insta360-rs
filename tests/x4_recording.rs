//! Required in qualification CI. Invoke with --ignored in a hydrated checkout.

use insta360_rs::{assets::sha256, CameraModel, InputSet, InsvReader};
use std::fs::{self, File};
use std::path::PathBuf;

fn fixture() -> PathBuf {
    std::env::var_os("INSTA360_RS_X4_SAMPLE")
        .expect("hydrate the X4 Git LFS recording")
        .into()
}

// Directory-slot order, size and digest independently read from the camera file.
const RECORDS: [(u8, u8, u64, &str); 8] = [
    (
        1,
        1,
        2950,
        "64044661de2571569d8f0ba0b7a4dd7c5d6d73f3c6fbb9c8e61d032ca80d11c6",
    ),
    (
        2,
        0,
        1228840,
        "08381beff84df49a6c832cf347086bc944983e96421003ea795d27ea99430ab5",
    ),
    (
        3,
        0,
        349120,
        "4883750dcd1fc248f27889beaedfb8068474c0a874216a07bfef2ca25be2a602",
    ),
    (
        4,
        0,
        8384,
        "6c304870f71e42cf1e3568d9fd3bcf7d4edf1ea17347edb1a01fa9e32b15149e",
    ),
    (
        9,
        0,
        24864,
        "bf3bc5e6aea1ff5bd7254c24a74cfc016acc26ed97c5be70162f0184c195c2af",
    ),
    (
        10,
        0,
        35,
        "87fa83c26bf50c749246b4d70fec92a57789f8cda707432b8ee790b9ead861fa",
    ),
    (
        11,
        0,
        133644,
        "0dd2eec1ad2acc132a2471404fa20e877c959950e6df592302ca399ec7d1983f",
    ),
    (
        22,
        0,
        8306836,
        "073777d1f9d23c0dbb54804b7989166a2c4b055928ce8d27466446765a287835",
    ),
];

#[test]
#[ignore = "real X4 qualification"]
fn recording_inventory_matches_original_bytes() {
    let path = fixture();
    assert_eq!(fs::metadata(&path).unwrap().len(), 182373634);
    let info = insta360_rs::probe(&InputSet::discover(&path).unwrap()).unwrap();
    assert_eq!(info.camera, CameraModel::X4);
    assert_eq!(info.firmware.as_deref(), Some("v1.8.30_build1"));
    assert_eq!(info.offset_versions, [1, 2, 3, 6]);
    assert_eq!(
        (info.gyro_sample_count, info.exposure_sample_count),
        (17456, 524)
    );
    assert_eq!(info.video_tracks.len(), 2);
    assert!(info
        .video_tracks
        .iter()
        .all(|v| (v.width, v.height) == (2880, 2880) && v.codec == "hvc1"));
    assert_eq!(
        (info.trailer.offset, info.trailer.size, info.trailer.version),
        (171740027, 10633607, 3)
    );
    let mut reader = InsvReader::new(File::open(path).unwrap()).unwrap();
    let inspected = reader.inspect().unwrap();
    assert_eq!(
        inspected.boxes.iter().map(|b| b.kind).collect::<Vec<_>>(),
        [*b"ftyp", *b"wide", *b"mdat", *b"moov"]
    );
    assert_eq!(inspected.records.len(), RECORDS.len());
    for (record, (id, fmt, size, digest)) in inspected.records.iter().zip(RECORDS) {
        assert_eq!((record.id, record.format, record.size), (id, fmt, size));
        assert_eq!(
            sha256(&reader.read_record_payload(record, size).unwrap()).to_hex(),
            digest
        );
    }
    let tracks = reader.video_presentation_timestamps().unwrap();
    let expected = (0..517)
        .map(|n: i64| (n * 1001 * 1_000_000 + 15000) / 30000)
        .collect::<Vec<_>>();
    assert_eq!(tracks, [expected.clone(), expected]);
}

#[cfg(feature = "media")]
#[test]
#[ignore = "real X4 qualification"]
fn unpack_preserves_packets_tail_and_auxiliary_records() {
    use serde_json::Value;
    let output = tempfile::tempdir().unwrap();
    let report =
        insta360_rs::extract(&InputSet::discover(fixture()).unwrap(), output.path()).unwrap();
    let manifest: Value =
        serde_json::from_reader(File::open(report.manifest_path).unwrap()).unwrap();
    let input = &manifest["inputs"][0];
    let base = output.path().join("input-00");
    for (key, digest) in [
        (
            "extra-info/tail.bin",
            "9093552c91eceb5e06d56698c0f2093e6bf3ab9e549e21df0261bf03e4bfb9b4",
        ),
        (
            "extra-info/directory.bin",
            "f07e13643bbd29d3a921ac5b70ef186ab404a57843b4d969815cae0585669b34",
        ),
    ] {
        assert_eq!(sha256(&fs::read(base.join(key)).unwrap()).to_hex(), digest);
    }
    let streams = input["media"]["streams"].as_array().unwrap();
    assert_eq!(streams.len(), 3);
    for (stream, (count, digest)) in streams.iter().zip([
        (
            517,
            "c1fe40da584797eb4b8e5ee5366a816aefba161bf09e81ad21a6658eb26e6967",
        ),
        (
            517,
            "15dc6d96af3dfa74865fcebe7d20e8bdc5f5c26efc4e49c61449d6b59f0f8212",
        ),
        (
            807,
            "db5d354f634d0e5ad0a92630af87b57bc5e96d7eabded1afc8c7aded24da5ca8",
        ),
    ]) {
        assert_eq!(stream["packet_count"], count);
        assert_eq!(
            sha256(&fs::read(base.join(stream["packet_payload"].as_str().unwrap())).unwrap())
                .to_hex(),
            digest
        );
    }
    let records = input["container"]["records"].as_array().unwrap();
    assert_eq!(records.len(), RECORDS.len());
    for (entry, (id, _, _, digest)) in records.iter().rev().zip(RECORDS) {
        assert_eq!(entry["directory_index"], id);
        assert_eq!(
            sha256(&fs::read(base.join(entry["raw_path"].as_str().unwrap())).unwrap()).to_hex(),
            digest
        );
    }
    let detail = |id| &records.iter().find(|r| r["id"] == id).unwrap()["decoded"];
    assert_eq!(detail(2)["chroma_offset"], 819240);
    let aaa = fs::read_to_string(base.join(detail(9)["path"].as_str().unwrap())).unwrap();
    let aaa: Vec<Value> = aaa
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(aaa.len(), 518);
    assert_eq!(
        (&aaa[0]["timestamp"], &aaa[517]["timestamp"]),
        (&Value::from(2839), &Value::from(20046))
    );
    assert_eq!(aaa[0]["iso"], 110);
    let groups = detail(10)["groups"].as_array().unwrap();
    assert_eq!(
        groups
            .iter()
            .map(|v| v["type"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [1, 2, 3, 4, 16, 17, 18]
    );
    assert!(groups
        .iter()
        .all(|v| v["timestamps"].as_array().unwrap().is_empty()));
    assert_eq!(detail(11)["sample_count"], 518);
    let images = detail(22)["images"].as_array().unwrap();
    assert_eq!(images.len(), 4);
    for (i, image) in images.iter().enumerate() {
        assert_eq!(image["data_offset"], 64 + i * 2076700);
        assert_eq!(image["size"], 2076672);
        assert_eq!(image["pixel_format"], "nv12");
    }
}

#[cfg(feature = "cli")]
#[test]
#[ignore = "real X4 qualification"]
fn cli_selects_exact_intact_ordinals_and_rejects_damaged_motion() {
    use std::process::Command;
    let directory = tempfile::tempdir().unwrap();
    let path = fixture();
    let export = |name: &str, selection: &str, values: &str, mode: &str| {
        Command::new(env!("CARGO_BIN_EXE_insta360-rs"))
            .arg("export-frames")
            .arg(&path)
            .arg(directory.path().join(name))
            .args([
                selection,
                values,
                "--backend",
                "cpu",
                "--width",
                "256",
                "--stabilization",
                mode,
            ])
            .output()
            .unwrap()
    };
    let output = export("indexed", "--indices", "40,99,300,303,339,360,399", "off");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // Compare every sparse result against an independent single-target seek.
    // Use the floor of native time so the first-at-or-after request selects
    // the same sample regardless of how its fractional microsecond rounds.
    for frame in [40_u64, 99, 300, 303, 339, 360, 399] {
        let timestamp = frame * 1001 * 1_000_000 / 30000;
        let seconds = format!("{}.{:06}", timestamp / 1_000_000, timestamp % 1_000_000);
        let output = export("timestamp", "--timestamps", &seconds, "off");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            fs::read(
                directory
                    .path()
                    .join(format!("indexed/frame_{frame:08}.png"))
            )
            .unwrap(),
            fs::read(
                directory
                    .path()
                    .join(format!("timestamp/frame_{timestamp:016}.png"))
            )
            .unwrap(),
            "sparse frame {frame}"
        );
    }
    let output = export("bad-video", "--indices", "0", "off");
    assert!(
        !output.status.success(),
        "damaged initial slices must not produce a concealed frame"
    );
    assert!(!directory
        .path()
        .join("bad-video/frame_00000000.png")
        .exists());
    let output = export("cross-gap", "--indices", "0,303", "direction-lock");
    assert!(!output.status.success());
    assert!(!directory
        .path()
        .join("cross-gap/frame_00000000.png")
        .exists());
}
