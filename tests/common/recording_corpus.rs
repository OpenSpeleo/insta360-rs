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
    pub camera_display_name: String,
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

/// Physical files in timeline order. The inner lists are simultaneous inputs.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    pub chapters: Vec<Vec<Original>>,
    pub discover: bool,
    pub complete: bool,
    #[serde(default)]
    pub layout_only: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Original {
    pub name: String,
    pub split: Option<String>,
    pub group: Option<Group>,
    pub realtime_clock: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub capture_type: u32,
    pub index: u32,
    pub total: u32,
    pub identified: bool,
}

impl Layout {
    pub fn paths(&self, id: &str) -> Vec<Vec<PathBuf>> {
        let variable = format!(
            "INSTA360_RS_{}_SAMPLE",
            id.to_ascii_uppercase().replace('-', "_")
        );
        if let Some(path) = std::env::var_os(&variable) {
            assert!(
                self.chapters.len() == 1 && self.chapters[0].len() == 1,
                "use INSTA360_RS_RECORDINGS_DIR for multi-file layout {id}"
            );
            return vec![vec![PathBuf::from(path)]];
        }
        let root = PathBuf::from(
            std::env::var_os("INSTA360_RS_RECORDINGS_DIR")
                .expect("set INSTA360_RS_RECORDINGS_DIR to use the LFS fixtures"),
        );
        self.chapters
            .iter()
            .map(|files| files.iter().map(|file| root.join(&file.name)).collect())
            .collect()
    }
}

pub fn layouts() -> std::collections::BTreeMap<String, Layout> {
    #[derive(Deserialize)]
    struct Catalog {
        layouts: std::collections::BTreeMap<String, Layout>,
    }
    let catalog: Catalog = serde_json::from_str(include_str!("../fixtures/recordings.json"))
        .expect("invalid LFS layout catalog");
    let mut names = std::collections::BTreeSet::new();
    for (id, layout) in &catalog.layouts {
        assert!((1..=4096).contains(&layout.chapters.len()), "{id}");
        for files in &layout.chapters {
            assert!((1..=2).contains(&files.len()), "{id}");
            for file in files {
                assert_eq!(
                    std::path::Path::new(&file.name)
                        .file_name()
                        .and_then(|s| s.to_str()),
                    Some(file.name.as_str())
                );
                assert!(
                    names.insert(file.name.to_ascii_lowercase()),
                    "duplicate original in {id}"
                );
            }
        }
    }
    assert!(!catalog.layouts.is_empty(), "empty LFS layout catalog");
    catalog.layouts
}

pub fn recording_path(id: &str) -> PathBuf {
    layouts()[id].paths(id)[0][0].clone()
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

/// Copy X4 into a test directory and insert an out-of-range gyro run with one
/// isolated original tick. Video packets and all other records remain intact.
pub fn x4_with_invalid_gyro(directory: &std::path::Path) -> PathBuf {
    use std::io::{Seek, SeekFrom, Write};

    let recording = recordings()
        .into_iter()
        .find(|recording| recording.id == "x4")
        .unwrap();
    let gyro_offset = recording.sdk["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|record| record["id"] == 3)
        .unwrap()["offset"]
        .as_u64()
        .unwrap();
    let destination = directory.join("invalid-gyro.insv");
    std::fs::copy(recording.path(), &destination).unwrap();
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .open(&destination)
        .unwrap();
    for index in 1536_u64..2560 {
        if index == 1540 {
            continue;
        }
        output
            .seek(SeekFrom::Start(gyro_offset + index * 20))
            .unwrap();
        output
            .write_all(&(1_000_000_000_i64 + index as i64 * 1000).to_le_bytes())
            .unwrap();
    }
    destination
}
