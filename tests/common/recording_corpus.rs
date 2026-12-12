//! Shared, test-only corpus used by the SDK and its desktop consumer.
#![allow(dead_code)] // Each test binary exercises a different subset of the same catalog.

use serde::Deserialize;
use serde_json::Value;
use std::path::PathBuf;

#[derive(Deserialize)]
pub struct CorpusStream {
    pub kind: String,
    pub codec: String,
    pub codec_tag: String,
    pub time_base: [i32; 2],
    pub packets: u64,
    pub payload_sha256: String,
    pub timing_sha256: String,
    pub extradata_sha256: String,
}

#[derive(Deserialize)]
pub struct Recording {
    pub id: String,
    pub camera: String,
    pub camera_name: String,
    pub firmware: String,
    pub size: u64,
    pub width: u32,
    pub height: u32,
    pub fps: [u32; 2],
    pub gyro_count: u64,
    pub exposure_count: u64,
    pub trailer_offset: u64,
    pub source_lens: u32,
    pub target_lens: u32,
    pub motion: String,
    pub streams: Vec<CorpusStream>,
    pub sdk: Value,
    pub desktop: Value,
}

impl Recording {
    pub fn path(&self) -> PathBuf {
        recording_path(&self.id)
    }

    pub fn record_ids(&self) -> Vec<u8> {
        self.sdk["records"]
            .as_array()
            .expect("catalog records")
            .iter()
            .map(|r| u8::try_from(r["id"].as_u64().expect("catalog record ID")).unwrap())
            .collect()
    }
}

pub fn recording_path(id: &str) -> PathBuf {
    let stem = id.to_ascii_uppercase().replace('-', "_");
    let name = format!("INSTA360_RS_{stem}_SAMPLE");
    if let Some(path) = std::env::var_os(&name) {
        return PathBuf::from(path);
    }
    let root = std::env::var_os("INSTA360_RS_RECORDINGS_DIR").unwrap_or_else(|| {
        panic!("set INSTA360_RS_RECORDINGS_DIR or {name} to use the LFS fixture")
    });
    PathBuf::from(root).join(format!("insta360-{}.insv", id))
}

pub fn recordings() -> Vec<Recording> {
    #[derive(Deserialize)]
    struct Catalog {
        recordings: Vec<Recording>,
    }
    let catalog: Catalog = serde_json::from_str(include_str!("../fixtures/recordings.json"))
        .expect("invalid LFS recording catalog");
    assert!(
        !catalog.recordings.is_empty(),
        "empty LFS recording catalog"
    );
    catalog.recordings
}

pub fn for_each_recording(check: impl Fn(&Recording)) {
    for recording in recordings() {
        eprintln!("Checking LFS recording {}", recording.id);
        check(&recording);
    }
}
