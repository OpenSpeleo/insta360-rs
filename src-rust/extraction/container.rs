//! Lossless, bounded extraction of container headers and proprietary tail data.

#[cfg(test)]
use std::fs;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::{Artifacts, ComponentExtraction, ExtractionInput, ProgressTracker};
use crate::error::io_error;
use crate::{Error, InsvReader, Result};

#[path = "auxiliary.rs"]
mod auxiliary;

const MAGIC: &[u8; 32] = b"8db42d694ccc418790edff439fe026bf";
#[cfg(test)]
use crate::container::v2::GYRO_MAGIC;
const MAX_BOXES: usize = 65_536;
const MAX_RECORDS: usize = 65_536;
const MAX_DECODE_SIZE: u64 = 8 * 1024 * 1024;
const COPY_BUFFER_SIZE: usize = 64 * 1024;

// Metadata can fan out into one file per two wire bytes. Keep one allowance
// across every record, eye and chapter, independent of raw preservation.
pub(super) struct MetadataBudget {
    bytes: u64,
    files: usize,
    warned: bool,
}

impl Default for MetadataBudget {
    fn default() -> Self {
        Self {
            bytes: 1024 * 1024,
            files: 4096,
            warned: false,
        }
    }
}

impl MetadataBudget {
    fn reserve(&mut self, bytes: u64, files: usize, warnings: &mut Vec<String>) -> bool {
        if bytes > self.bytes || files > self.files {
            if !self.warned {
                warnings.push("V3 metadata expansion limit reached. Additional decoded settings and calibration files may be omitted. Original records are preserved.".into());
                self.warned = true;
            }
            return false;
        }
        self.bytes -= bytes;
        self.files -= files;
        true
    }
}

#[derive(Clone, Debug)]
struct Record {
    id: u8,
    format: u8,
    offset: u64,
    size: u64,
    directory_index: Option<usize>,
}

#[derive(Debug)]
struct Tail {
    version: u32,
    start: u64,
    media_end: u64,
    valid: bool,
    framing: &'static str,
    records: Vec<Record>,
    directory: Option<(u64, u64)>,
    metadata: Option<(u64, u64)>,
    gyro: Option<(u64, u64)>,
}

struct Extractor<'a, 'progress> {
    input: &'a Path,
    output: &'a mut Artifacts,
    file: File,
    file_size: u64,
    files: Vec<PathBuf>,
    warnings: Vec<String>,
    progress: &'a mut ProgressTracker<'progress>,
}

#[cfg(test)]
pub(super) fn extract_container(input: &Path, output_dir: &Path) -> Result<ComponentExtraction> {
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut callback = |_| {};
    let mut progress = ProgressTracker::new(&cancel, &mut callback, 1, 0);
    extract_container_controlled(
        &ExtractionInput::open(input)?,
        &mut Artifacts::fixture(output_dir),
        &mut progress,
        &mut MetadataBudget::default(),
    )
}

pub(super) fn extract_container_controlled(
    source: &ExtractionInput<'_>,
    output_dir: &mut Artifacts,
    progress: &mut ProgressTracker<'_>,
    budget: &mut MetadataBudget,
) -> Result<ComponentExtraction> {
    progress.copied(0)?;
    let file = source.reader()?;
    let input = source.path;
    let file_size = source.metadata()?.len();
    let mut extractor = Extractor {
        input,
        output: output_dir,
        file,
        file_size,
        files: Vec::new(),
        warnings: Vec::new(),
        progress,
    };
    let tail = extractor.detect_tail()?;
    let media_end = tail.as_ref().map_or(file_size, |tail| tail.media_end);
    let v3_start = tail
        .as_ref()
        .filter(|tail| tail.version == 3)
        .map(|tail| tail.start);
    let boxes = extractor.extract_boxes(media_end, v3_start)?;
    let mut records = Vec::new();
    let mut trailer = Value::Null;
    if let Some(tail) = tail {
        let raw_path = PathBuf::from("extra-info/tail.bin");
        if !extractor.files.contains(&raw_path) {
            extractor.copy_range(tail.start, file_size - tail.start, &raw_path)?;
        }
        trailer = json!({
            "version": tail.version,
            "framing": tail.framing,
            "valid": tail.valid,
            "offset": tail.start,
            "size": file_size - tail.start,
            "raw_path": raw_path,
        });
        if let Some((offset, size)) = tail.directory {
            let path = PathBuf::from("extra-info/directory.bin");
            extractor.copy_range(offset, size, &path)?;
            trailer["directory"] = json!({"offset": offset, "size": size, "raw_path": path});
        }
        for (index, record) in tail.records.iter().enumerate() {
            records.push(extractor.extract_record(index, record, budget)?);
        }
        if tail.valid && tail.version == 3 {
            // A simulation record needs an unambiguous companion clock. Other
            // auxiliary records identify their layout in the payload itself.
            let mut clocks = tail.records.iter().filter(|r| r.id == 9 && r.format == 0);
            let aaa = clocks.next().filter(|_| clocks.next().is_none());
            for (index, (record, description)) in tail.records.iter().zip(&mut records).enumerate()
            {
                match extractor.auxiliary_details(index, record, aaa) {
                    Ok(Some((encoding, details))) => {
                        description["encoding"] = json!(encoding);
                        description["decoded"] = details;
                    }
                    Err(Error::InvalidMedia(reason)) => extractor
                        .warnings
                        .push(format!("Record {index}: {reason}; raw payload retained")),
                    Err(error) => return Err(error),
                    Ok(None) => {}
                }
            }
        }
        if let Some((offset, size)) = tail.metadata {
            let path = PathBuf::from("extra-info/metadata-v2.bin");
            extractor.copy_range(offset, size, &path)?;
            let decoded = extractor.extract_json(offset, size, "metadata/v2.json")?;
            records.push(json!({
                "region": "metadata", "encoding": "json", "offset": offset,
                "size": size, "raw_path": path, "decoded": decoded,
            }));
        }
        if let Some((offset, size)) = tail.gyro {
            let path = PathBuf::from("extra-info/gyro-v2.pb");
            extractor.copy_range(offset, size, &path)?;
            let decoded = match extractor.extract_v2_gyro(offset, size) {
                Ok(decoded) => decoded,
                Err(Error::InvalidMedia(message)) => {
                    extractor
                        .warnings
                        .push(format!("V2 gyro envelope remains opaque: {message}"));
                    Value::Null
                }
                Err(error) => return Err(error),
            };
            records.push(json!({
                "region": "gyro", "encoding": "protobuf_envelope", "offset": offset,
                "size": size, "raw_path": path, "decoded": decoded,
            }));
        }
    } else {
        extractor.warnings.push(
            "No recognized ExtraInfo terminal signature; container and media extraction remain available".into(),
        );
    }
    Ok(ComponentExtraction {
        item_count: records.len(),
        description: json!({"file_size": file_size, "boxes": boxes, "trailer": trailer, "records": records}),
        files: extractor.files,
        warnings: extractor.warnings,
    })
}

impl Extractor<'_, '_> {
    fn read(&mut self, offset: u64, size: usize) -> Result<Vec<u8>> {
        self.progress.copied(0)?;
        if offset > self.file_size || size as u64 > self.file_size - offset {
            return Err(invalid("read exceeds the input file"));
        }
        self.file
            .seek(SeekFrom::Start(offset))
            .map_err(|error| io_error(self.input, error))?;
        let mut bytes = vec![0; size];
        self.file
            .read_exact(&mut bytes)
            .map_err(|error| io_error(self.input, error))?;
        Ok(bytes)
    }

    fn copy_range(&mut self, offset: u64, size: u64, relative: &Path) -> Result<()> {
        if offset > self.file_size || size > self.file_size - offset {
            return Err(invalid("copy range exceeds the input file"));
        }
        let mut destination = self.output.create(relative)?;
        self.file
            .seek(SeekFrom::Start(offset))
            .map_err(|error| io_error(self.input, error))?;
        let mut remaining = size;
        let mut buffer = [0; COPY_BUFFER_SIZE];
        // Record the final receipt before yielding to a progress callback.
        let mut copied = 0;
        while remaining > 0 {
            self.progress.copied(copied)?;
            let count = remaining.min(buffer.len() as u64) as usize;
            self.file
                .read_exact(&mut buffer[..count])
                .map_err(|error| io_error(self.input, error))?;
            destination
                .write_all(&buffer[..count])
                .map_err(|error| io_error(self.output.root.join(relative), error))?;
            remaining -= count as u64;
            copied = count;
        }
        self.output.finish(destination)?;
        self.progress.copied(copied)?;
        self.files.push(relative.to_path_buf());
        Ok(())
    }

    fn write_bytes(&mut self, relative: &Path, bytes: &[u8]) -> Result<()> {
        self.progress.copied(0)?;
        let mut destination = self.output.create(relative)?;
        destination
            .write_all(bytes)
            .map_err(|error| io_error(self.output.root.join(relative), error))?;
        self.output.finish(destination)?;
        self.progress.copied(bytes.len())?;
        self.files.push(relative.to_path_buf());
        Ok(())
    }

    fn write_json(&mut self, relative: &Path, value: &Value) -> Result<()> {
        self.progress.copied(0)?;
        let mut destination = self.output.create(relative)?;
        serde_json::to_writer_pretty(&mut destination, value).map_err(|error| {
            Error::Media(format!(
                "could not write {}: {error}",
                self.output.root.join(relative).display()
            ))
        })?;
        destination
            .write_all(b"\n")
            .map_err(|error| io_error(self.output.root.join(relative), error))?;
        self.output.finish(destination)?;
        self.files.push(relative.to_path_buf());
        Ok(())
    }

    fn detect_tail(&mut self) -> Result<Option<Tail>> {
        if self.file_size < 40 {
            return Ok(None);
        }
        let footer = self.read(self.file_size - 40, 40)?;
        if &footer[8..] != MAGIC {
            return Ok(None);
        }
        let version = le_u32(&footer[4..8]);
        let mut tail = Tail {
            version,
            start: self.file_size - 40,
            media_end: self.file_size,
            valid: false,
            framing: "unsupported",
            records: Vec::new(),
            directory: None,
            metadata: None,
            gyro: None,
        };
        let result = match version {
            2 => self.parse_v2(&mut tail, u64::from(le_u32(&footer[..4]))),
            3 => self.parse_v3(&mut tail, u64::from(le_u32(&footer[..4]))),
            _ => {
                self.warnings.push(format!(
                    "Unsupported ExtraInfo version {version}; raw terminal bytes were preserved"
                ));
                return Ok(Some(tail));
            }
        };
        match result {
            Ok(()) => tail.valid = true,
            Err(Error::InvalidMedia(message)) => {
                tail.records.clear();
                tail.directory = None;
                self.warnings.push(format!(
                    "Damaged ExtraInfo V{version}: {message}; available raw bytes were preserved"
                ));
            }
            Err(error) => return Err(error),
        }
        Ok(Some(tail))
    }

    fn parse_v2(&mut self, tail: &mut Tail, metadata_size: u64) -> Result<()> {
        tail.framing = "v2";
        let layout = crate::container::v2::V2Layout::read(
            self.file_size,
            metadata_size,
            |position, size| self.read(position, size),
        )?;
        tail.start = layout
            .gyro_header
            .map_or(layout.metadata_start, |(header, _)| header);
        tail.media_end = tail.start;
        tail.metadata = Some((layout.metadata_start, metadata_size));
        if let Some(gyro) = layout.gyro()? {
            tail.start = gyro.offset;
            tail.media_end = gyro.offset;
            tail.gyro = Some((gyro.offset, gyro.size));
        }
        Ok(())
    }

    fn parse_v3(&mut self, tail: &mut Tail, extra_size: u64) -> Result<()> {
        tail.framing = "v3";
        if self.file_size < 72 || extra_size < 72 {
            return Err(invalid(
                "V3 terminal header or ExtraInfo size is shorter than 72 bytes",
            ));
        }
        let payload_start = self
            .file_size
            .checked_sub(extra_size)
            .ok_or_else(|| invalid("V3 ExtraInfo size exceeds the file"))?;
        tail.start = payload_start;
        self.progress.copied(0)?;
        let layout_result = InsvReader::new(&mut self.file)?
            .container_layout_controlled(MAX_BOXES, &mut || self.progress.copied(0));
        let (_, layout) = match layout_result {
            Ok(layout) => layout,
            Err(Error::InvalidMedia(message)) => {
                // Keep a recognizable wrapper with damaged tails. Do not read
                // before a successfully validated raw boundary: it may be mdat.
                let length = payload_start.min(18);
                let prefix = self.read(payload_start - length, length as usize)?;
                if length >= 8 && prefix.ends_with(b"inst") {
                    tail.start = payload_start - 8;
                } else if length == 18 && &prefix[4..8] == b"inst" && prefix[8..] == [0; 10] {
                    tail.start = payload_start - 18;
                }
                return Err(Error::InvalidMedia(format!(
                    "V3 candidate is not a valid top-level inst box or raw trailer boundary: {message}"
                )));
            }
            Err(other) => return Err(other),
        };
        let layout = layout.ok_or_else(|| invalid("missing V3 trailer layout"))?;
        tail.start = layout.offset;
        tail.media_end = if layout.offset != layout.payload_offset {
            self.file_size
        } else {
            layout.offset
        };
        let payload_start = layout.payload_offset;
        let terminal_start = self.file_size - 72;
        if terminal_start == payload_start {
            tail.framing = "v3_empty";
            return Ok(());
        }
        if terminal_start - payload_start < 6 {
            return Err(invalid("partial V3 record footer"));
        }
        let final_footer = self.read(terminal_start - 6, 6)?;
        if final_footer[0] == 0 && final_footer[1] == 0 {
            tail.framing = "v3_indexed";
            self.parse_directory(tail, payload_start, terminal_start, &final_footer)?;
        } else {
            tail.framing = "v3_sequential";
            let mut cursor = terminal_start;
            while cursor > payload_start {
                if tail.records.len() == MAX_RECORDS {
                    return Err(invalid(
                        "V3 sequential record count exceeds the extraction limit",
                    ));
                }
                let footer_start = cursor
                    .checked_sub(6)
                    .filter(|value| *value >= payload_start)
                    .ok_or_else(|| invalid("partial V3 sequential footer or leftover prefix"))?;
                let footer = self.read(footer_start, 6)?;
                let size = u64::from(le_u32(&footer[2..6]));
                let offset = footer_start
                    .checked_sub(size)
                    .filter(|value| *value >= payload_start)
                    .ok_or_else(|| invalid("V3 sequential record exceeds its region"))?;
                tail.records.push(Record {
                    id: footer[1],
                    format: footer[0],
                    offset,
                    size,
                    directory_index: None,
                });
                cursor = offset;
            }
            tail.records.reverse();
        }
        Ok(())
    }

    fn parse_directory(
        &mut self,
        tail: &mut Tail,
        payload_start: u64,
        terminal_start: u64,
        footer: &[u8],
    ) -> Result<()> {
        let directory_size = u64::from(le_u32(&footer[2..6]));
        if !directory_size.is_multiple_of(10) || directory_size / 10 > MAX_RECORDS as u64 {
            return Err(invalid(
                "V3 directory length is not a multiple of ten or exceeds the record limit",
            ));
        }
        let directory_start = (terminal_start - 6)
            .checked_sub(directory_size)
            .filter(|value| *value >= payload_start)
            .ok_or_else(|| invalid("V3 directory exceeds the record region"))?;
        for index in 0..(directory_size / 10) as usize {
            let entry = self.read(directory_start + index as u64 * 10, 10)?;
            // Indexed tails may reserve empty slots for absent record IDs.
            // These ten zero bytes describe no payload and have no footer.
            if entry.iter().all(|byte| *byte == 0) {
                continue;
            }
            if entry[0] == 0 {
                return Err(invalid(
                    "nonempty V3 directory slot uses reserved record ID zero",
                ));
            }
            let size = u64::from(le_u32(&entry[2..6]));
            let offset = payload_start
                .checked_add(u64::from(le_u32(&entry[6..10])))
                .ok_or_else(|| invalid("V3 record offset overflow"))?;
            let end = offset
                .checked_add(size)
                .and_then(|value| value.checked_add(6))
                .filter(|value| *value <= directory_start)
                .ok_or_else(|| {
                    invalid("V3 indexed record overlaps the directory or exceeds its region")
                })?;
            let record_footer = self.read(end - 6, 6)?;
            if record_footer[0] != entry[1]
                || record_footer[1] != entry[0]
                || le_u32(&record_footer[2..6]) != le_u32(&entry[2..6])
            {
                return Err(invalid(
                    "V3 record footer does not match its directory entry",
                ));
            }
            tail.records.push(Record {
                id: entry[0],
                format: entry[1],
                offset,
                size,
                directory_index: Some(index),
            });
        }
        tail.records.sort_by_key(|record| record.offset);
        for pair in tail.records.windows(2) {
            if pair[0].offset + pair[0].size + 6 > pair[1].offset {
                return Err(invalid(
                    "V3 directory contains overlapping or duplicate record ranges",
                ));
            }
        }
        tail.directory = Some((directory_start, directory_size));
        Ok(())
    }

    fn extract_boxes(&mut self, end: u64, v3_start: Option<u64>) -> Result<Vec<Value>> {
        let mut boxes = Vec::new();
        let mut cursor = 0;
        while cursor < end {
            if end - cursor < 8 || boxes.len() == MAX_BOXES {
                self.warnings.push(format!("Container scan stopped at byte {cursor}: partial box header or box count limit"));
                break;
            }
            let header = self.read(cursor, 8)?;
            let kind: [u8; 4] = header[4..8].try_into().expect("four-byte box type");
            let size_word = be_u32(&header[..4]);
            let (size, header_size) = match size_word {
                0 => (end - cursor, 8),
                1 if end - cursor >= 16 => {
                    let extended = self.read(cursor + 8, 8)?;
                    (
                        u64::from_be_bytes(extended.try_into().expect("eight-byte extended size")),
                        16,
                    )
                }
                1 => {
                    self.warnings
                        .push(format!("Truncated extended box header at byte {cursor}"));
                    break;
                }
                size => (u64::from(size), 8),
            };
            if size < header_size || size > end - cursor {
                self.warnings.push(format!(
                    "Invalid box size at byte {cursor}; unparsed bytes were preserved"
                ));
                break;
            }
            let name = safe_box_name(kind);
            // The original inst box is kept here even when its tail is damaged.
            let relative = if kind == *b"inst"
                && v3_start == Some(cursor)
                && size == self.file_size - cursor
            {
                // One artifact serves both the complete box and the raw tail.
                PathBuf::from("extra-info/tail.bin")
            } else if kind == *b"mdat" {
                PathBuf::from(format!("container/{:04}-{name}.header.bin", boxes.len()))
            } else {
                PathBuf::from(format!("container/{:04}-{name}.box", boxes.len()))
            };
            self.copy_range(
                cursor,
                if kind == *b"mdat" { header_size } else { size },
                &relative,
            )?;
            boxes.push(json!({
                "type": String::from_utf8_lossy(&kind), "type_hex": hex(&kind),
                "offset": cursor, "size": size, "header_size": header_size,
                "raw_path": relative, "payload_preserved": kind != *b"mdat",
            }));
            cursor += size;
        }
        if cursor < end {
            self.copy_range(cursor, end - cursor, Path::new("container/unparsed.bin"))?;
        }
        Ok(boxes)
    }

    fn extract_record(
        &mut self,
        index: usize,
        record: &Record,
        budget: &mut MetadataBudget,
    ) -> Result<Value> {
        let signature = self.read(record.offset, record.size.min(16) as usize)?;
        let extension = image_extension(&signature).unwrap_or(match (record.id, record.format) {
            (1, 1) => "pb",
            _ => "bin",
        });
        let raw_path = PathBuf::from(format!(
            "extra-info/records/{index:04}-id{:02x}-format{:02x}.{extension}",
            record.id, record.format
        ));
        self.copy_range(record.offset, record.size, &raw_path)?;
        let mut description = json!({
            "id": record.id, "format": record.format, "offset": record.offset, "size": record.size,
            "record_type": crate::container::record_type_name(record.id),
            "physical_index": index, "directory_index": record.directory_index, "raw_path": raw_path,
            "encoding": "opaque",
        });
        if record.id == 1
            && matches!(record.format, 1 | 2)
            && !budget.reserve(record.size, 1, &mut self.warnings)
        {
            description["metadata_expansion_limited"] = json!(true);
            return Ok(description);
        }
        match (record.id, record.format) {
            (1, 1) => {
                let bytes = self.read(record.offset, record.size as usize)?;
                match crate::container::parse_metadata(&bytes) {
                    Ok(metadata) => {
                        let artifacts = metadata.offsets.len()
                            + metadata.profile_extensions.len()
                            + metadata.profile_entries().count();
                        if !budget.reserve(0, artifacts, &mut self.warnings) {
                            description["metadata_expansion_limited"] = json!(true);
                            return Ok(description);
                        }
                        self.progress.check()?;
                        let path = PathBuf::from(format!("metadata/record-{index:04}.json"));
                        let mut parsed = serde_json::to_value(&metadata).map_err(|error| {
                            Error::Media(format!("could not serialize INSV metadata: {error}"))
                        })?;
                        parsed["capture_details"] = json!(metadata.capture_details());
                        self.write_json(&path, &parsed)?;
                        // Every extension has a byte-exact artifact below. Keep
                        // its byte array out of repeated manifest previews.
                        parsed
                            .as_object_mut()
                            .expect("metadata is an object")
                            .remove("profile_extensions");
                        description["encoding"] = json!("protobuf_metadata");
                        description["decoded"] = json!({"path": path, "metadata": parsed});
                        let mut calibration = Vec::new();
                        for (offset_index, offset) in metadata.offsets.iter().enumerate() {
                            let form = if offset.original {
                                "original"
                            } else {
                                "current"
                            };
                            let path = PathBuf::from(format!("calibration/record-{index:04}-offset-{offset_index:03}-v{}-{form}.txt", offset.version));
                            self.write_bytes(&path, offset.value.as_bytes())?;
                            calibration.push(json!({"version": offset.version, "original": offset.original, "path": path}));
                        }
                        for (extension_index, bytes) in
                            metadata.profile_extensions.iter().enumerate()
                        {
                            let path = PathBuf::from(format!("calibration/record-{index:04}-extension-145-{extension_index:03}.pb"));
                            self.write_bytes(&path, bytes)?;
                            calibration.push(
                                json!({"extension_index":extension_index,"field":145,"path":path}),
                            );
                        }
                        for (profile_index, profile) in metadata.profile_entries().enumerate() {
                            let path = PathBuf::from(format!(
                                "calibration/record-{index:04}-profile-{profile_index:03}.pb"
                            ));
                            self.write_bytes(&path, profile.payload)?;
                            calibration.push(json!({"name": profile.name, "path": path,
                                "extension_index":profile.extension_index, "group":profile.group, "scalar":profile.scalar}));
                        }
                        description["calibration"] = json!(calibration);
                    }
                    Err(error) => self
                        .warnings
                        .push(format!("Metadata record {index} remains opaque: {error}")),
                }
            }
            (1, 2) => {
                description["encoding"] = json!("json_metadata");
                description["decoded"] = self.extract_json(
                    record.offset,
                    record.size,
                    &format!("metadata/record-{index:04}.json"),
                )?;
            }
            (1, format) => self.warnings.push(format!(
                "Metadata record {index} uses unsupported format {format}; raw payload preserved"
            )),
            _ => {}
        }
        Ok(description)
    }

    fn extract_json(&mut self, offset: u64, size: u64, relative: &str) -> Result<Value> {
        if size > MAX_DECODE_SIZE {
            self.warnings.push(format!("JSON metadata at byte {offset} exceeds the {MAX_DECODE_SIZE}-byte decode limit; raw payload preserved"));
            return Ok(Value::Null);
        }
        let bytes = self.read(offset, size as usize)?;
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(value) => {
                self.write_json(Path::new(relative), &value)?;
                Ok(json!({"path": relative, "metadata": value}))
            }
            Err(error) => {
                self.warnings.push(format!("JSON metadata at byte {offset} could not be decoded: {error}; raw payload preserved"));
                Ok(Value::Null)
            }
        }
    }

    fn extract_v2_gyro(&mut self, offset: u64, size: u64) -> Result<Value> {
        let fields = self.protobuf_fields(offset, size)?;
        let mut envelopes = Vec::new();
        for (index, field) in fields.iter().enumerate() {
            if field.number != 1 || field.wire != 2 {
                continue;
            }
            let nested = self.protobuf_fields(field.offset, field.size)?;
            let mut decoded =
                json!({"fields": nested.iter().map(WireField::description).collect::<Vec<_>>()});
            let mut samples = Vec::new();
            for (sample_index, field) in nested.iter().enumerate() {
                match (field.number, field.wire) {
                    (1, 0) => decoded["time_offset"] = json!(field.scalar as i64),
                    (2, 0) => decoded["application_state"] = json!(field.scalar != 0),
                    (3, 0) => decoded["declared_sample_count"] = json!(field.scalar as i32),
                    (4, 0) => decoded["camera_family"] = json!(field.scalar),
                    (7, 2) => {
                        let path = PathBuf::from(format!(
                            "extra-info/gyro-v2-envelope-{index:03}-samples-{sample_index:03}.bin"
                        ));
                        self.copy_range(field.offset, field.size, &path)?;
                        samples.push(json!({"offset": field.offset, "size": field.size, "raw_path": path, "encoding": "opaque"}));
                    }
                    _ => {}
                }
            }
            decoded["samples"] = json!(samples);
            envelopes.push(decoded);
        }
        let value = json!({"fields": fields.iter().map(WireField::description).collect::<Vec<_>>(), "envelopes": envelopes});
        let path = Path::new("metadata/gyro-v2.json");
        self.write_json(path, &value)?;
        Ok(json!({"path": path, "envelope": value}))
    }

    fn protobuf_fields(&mut self, offset: u64, size: u64) -> Result<Vec<WireField>> {
        let end = offset
            .checked_add(size)
            .filter(|end| *end <= self.file_size)
            .ok_or_else(|| invalid("protobuf message exceeds the file"))?;
        let mut cursor = offset;
        let mut fields = Vec::new();
        while cursor < end {
            if fields.len() == MAX_RECORDS {
                return Err(invalid("protobuf field count exceeds the extraction limit"));
            }
            let key = self.varint(&mut cursor, end)?;
            if key >> 3 == 0 || key >> 3 > (1 << 29) - 1 {
                return Err(invalid("invalid protobuf field number"));
            }
            let wire = (key & 7) as u8;
            let mut field = WireField {
                number: (key >> 3) as u32,
                wire,
                offset: cursor,
                size: 0,
                scalar: 0,
            };
            match wire {
                0 => field.scalar = self.varint(&mut cursor, end)?,
                1 | 5 => {
                    field.size = if wire == 1 { 8 } else { 4 };
                    if field.size > end - cursor {
                        return Err(invalid("truncated protobuf fixed-width field"));
                    }
                    let bytes = self.read(cursor, field.size as usize)?;
                    field.scalar = if wire == 1 {
                        u64::from_le_bytes(bytes.try_into().expect("eight bytes"))
                    } else {
                        u64::from(le_u32(&bytes))
                    };
                    cursor += field.size;
                }
                2 => {
                    field.size = self.varint(&mut cursor, end)?;
                    field.offset = cursor;
                    if field.size > end - cursor {
                        return Err(invalid("protobuf bytes exceed the enclosing message"));
                    }
                    cursor += field.size;
                }
                _ => return Err(invalid("unsupported protobuf wire type")),
            }
            fields.push(field);
        }
        Ok(fields)
    }

    fn varint(&mut self, cursor: &mut u64, end: u64) -> Result<u64> {
        let mut value = 0;
        for shift in (0..70).step_by(7) {
            if *cursor >= end {
                return Err(invalid("truncated protobuf varint"));
            }
            let byte = self.read(*cursor, 1)?[0];
            *cursor += 1;
            if shift == 63 && byte > 1 {
                return Err(invalid("protobuf varint overflows u64"));
            }
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(invalid("protobuf varint exceeds ten bytes"))
    }
}

struct WireField {
    number: u32,
    wire: u8,
    offset: u64,
    size: u64,
    scalar: u64,
}

impl WireField {
    fn description(&self) -> Value {
        if self.wire == 2 {
            json!({"number": self.number, "wire_type": self.wire, "offset": self.offset, "size": self.size})
        } else {
            json!({"number": self.number, "wire_type": self.wire, "raw_value": self.scalar})
        }
    }
}

fn invalid(message: &str) -> Error {
    Error::InvalidMedia(message.into())
}

fn le_u32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes.try_into().expect("four-byte little-endian integer"))
}

fn be_u32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes(bytes.try_into().expect("four-byte big-endian integer"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn safe_box_name(kind: [u8; 4]) -> String {
    if kind.iter().all(u8::is_ascii_alphanumeric) {
        String::from_utf8(kind.to_vec()).expect("ASCII box name")
    } else {
        hex(&kind)
    }
}

fn image_extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("jpg")
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP".as_slice()) {
        Some("webp")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::{tempdir, TempDir};

    fn boxed(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut bytes = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(kind);
        bytes.extend_from_slice(payload);
        bytes
    }

    fn prefix() -> Vec<u8> {
        let mut bytes = boxed(b"ftyp", b"isom\0\0\0\0isom");
        bytes.extend(boxed(b"mdat", &[0xab; 37]));
        bytes.extend(boxed(b"zZ99", b"private box"));
        bytes
    }

    fn v3(records: &[(u8, u8, &[u8])], directory_order: Option<&[usize]>) -> Vec<u8> {
        let mut payload = Vec::new();
        let mut entries = Vec::new();
        for (id, format, bytes) in records {
            let mut entry = vec![*id, *format];
            entry.extend((bytes.len() as u32).to_le_bytes());
            entry.extend((payload.len() as u32).to_le_bytes());
            entries.push(entry);
            payload.extend_from_slice(bytes);
            payload.extend([*format, *id]);
            payload.extend((bytes.len() as u32).to_le_bytes());
        }
        if let Some(order) = directory_order {
            for index in order {
                payload.extend(&entries[*index]);
            }
            payload.extend([0, 0]);
            payload.extend(((order.len() * 10) as u32).to_le_bytes());
        }
        let extra_size = (payload.len() + 72) as u32;
        payload.extend([0x55; 32]);
        payload.extend(extra_size.to_le_bytes());
        payload.extend(3_u32.to_le_bytes());
        payload.extend(MAGIC);
        let mut bytes = prefix();
        bytes.extend(boxed(b"inst", &payload));
        bytes
    }

    fn unboxed_v3(records: &[(u8, u8, &[u8])], directory_order: Option<&[usize]>) -> Vec<u8> {
        let mut bytes = v3(records, directory_order);
        bytes.drain(prefix().len()..prefix().len() + 8);
        bytes
    }

    fn v2(metadata: &[u8], gyro: Option<&[u8]>) -> Vec<u8> {
        let mut bytes = prefix();
        if let Some(gyro) = gyro {
            bytes.extend_from_slice(gyro);
            bytes.extend((gyro.len() as u32).to_le_bytes());
            bytes.extend([0x66; 8]);
            bytes.extend(GYRO_MAGIC);
        }
        bytes.extend_from_slice(metadata);
        bytes.extend((metadata.len() as u32).to_le_bytes());
        bytes.extend(2_u32.to_le_bytes());
        bytes.extend(MAGIC);
        bytes
    }

    fn extract(bytes: &[u8]) -> (TempDir, ComponentExtraction) {
        let directory = tempdir().unwrap();
        let input = directory.path().join("input.insv");
        let output = directory.path().join("output");
        fs::write(&input, bytes).unwrap();
        fs::create_dir(&output).unwrap();
        let result = extract_container(&input, &output).unwrap();
        for path in &result.files {
            assert!(path.is_relative());
            assert!(output.join(path).is_file(), "{}", path.display());
        }
        (directory, result)
    }

    fn artifact(directory: &TempDir, description: &Value, key: &str) -> Vec<u8> {
        fs::read(
            directory
                .path()
                .join("output")
                .join(description[key].as_str().unwrap()),
        )
        .unwrap()
    }

    #[test]
    fn indexed_tail_preserves_unknown_repeated_records_and_original_directory_order() {
        let png = b"\x89PNG\r\n\x1a\nopaque image bytes";
        let bytes = v3(
            &[(0xfe, 8, b"first"), (2, 77, png), (0xfe, 9, b"second")],
            Some(&[2, 0, 1]),
        );
        let (directory, result) = extract(&bytes);
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
        assert_eq!(result.item_count, 3);
        assert_eq!(result.description["trailer"]["framing"], "v3_indexed");
        let records = result.description["records"].as_array().unwrap();
        assert_eq!(records[0]["directory_index"], 1);
        assert_eq!(records[1]["directory_index"], 2);
        assert_eq!(records[2]["directory_index"], 0);
        assert_eq!(artifact(&directory, &records[0], "raw_path"), b"first");
        assert_eq!(artifact(&directory, &records[2], "raw_path"), b"second");
        assert_eq!(artifact(&directory, &records[1], "raw_path"), png);
        assert!(records[1]["raw_path"].as_str().unwrap().ends_with(".png"));
        assert_eq!(records[1]["encoding"], "opaque");
        assert_eq!(records[1]["record_type"], "EXTRA_TYPE_THUMBNAIL");
        assert!(records[0]["record_type"].is_null());
        assert_eq!(
            artifact(&directory, &result.description["trailer"], "raw_path"),
            &bytes[prefix().len()..]
        );
        let boxes = result.description["boxes"].as_array().unwrap();
        assert_eq!(
            artifact(&directory, &boxes[2], "raw_path"),
            boxed(b"zZ99", b"private box")
        );
        assert_eq!(artifact(&directory, &boxes[1], "raw_path").len(), 8);
        assert_eq!(boxes[1]["payload_preserved"], false);
    }

    #[test]
    fn shared_v3_scan_preserves_extraction_box_limit_and_cancellation() {
        let mut bytes = Vec::new();
        for _ in 0..4097 {
            bytes.extend(boxed(b"free", &[]));
        }
        let source = unboxed_v3(&[], None);
        bytes.extend_from_slice(&source[prefix().len()..]);
        let directory = tempdir().unwrap();
        let input = directory.path().join("many-boxes.insv");
        let output = directory.path().join("unused-output");
        fs::write(&input, &bytes).unwrap();
        use std::sync::atomic::{AtomicBool, Ordering};
        let cancel = AtomicBool::new(false);
        let mut callback = |_| {};
        let mut progress = ProgressTracker::new(&cancel, &mut callback, 1, bytes.len() as u64);
        let mut extractor = Extractor {
            input: &input,
            output: &mut Artifacts::fixture(&output),
            file: File::open(&input).unwrap(),
            file_size: bytes.len() as u64,
            files: Vec::new(),
            warnings: Vec::new(),
            progress: &mut progress,
        };
        assert!(extractor.detect_tail().unwrap().unwrap().valid);
        cancel.store(true, Ordering::Relaxed);
        assert!(matches!(extractor.detect_tail(), Err(Error::Cancelled)));
        cancel.store(false, Ordering::Relaxed);
        assert!(extractor.detect_tail().unwrap().unwrap().valid);
    }

    #[test]
    fn auxiliary_decoding_follows_record_headers_stride_and_clock_without_camera_profiles() {
        let metadata = b"\x12\x06Future";
        let mut aaa = [0u8; 96];
        aaa[48] = 1;
        let mut isp = vec![0; 1000];
        isp[..3].copy_from_slice(&[1, 232, 3]);
        isp[7] = 5;
        let mut flicker = [0; 18];
        flicker[9] = 1;
        for (stride, counter) in [(258, 0), (259, 0), (267, 0), (2048, 45)] {
            let mut simulation = vec![0; 2 * stride];
            simulation[stride + counter] = 1;
            let parts: &[(u8, u8, &[u8])] = &[
                (1, 1, metadata),
                (9, 0, &aaa),
                (11, 0, &simulation),
                (28, 0, &isp),
                (29, 0, &flicker),
            ];
            let (directory, result) = extract(&v3(parts, Some(&[0, 1, 2, 3, 4])));
            let records = &result.description["records"];
            assert_eq!(records[1]["encoding"], "aaa");
            assert_eq!(records[2]["encoding"], "aaa_simulation");
            assert_eq!(records[2]["decoded"]["stride"], stride);
            assert_eq!(records[3]["encoding"], "static_isp");
            assert_eq!(records[4]["encoding"], "ae_flicker");
            assert_eq!(artifact(&directory, &records[2], "raw_path"), simulation);
        }
        for stride in [258, 259] {
            // Only the second row disagrees with the AAA clock.
            let simulation = vec![0; stride * 2];
            for parts in [
                vec![(9, 0, &aaa[..]), (11, 0, &simulation[..])],
                vec![(9, 0, &aaa[..]), (9, 0, &aaa[..]), (11, 0, &simulation[..])],
            ] {
                let (directory, result) = extract(&v3(&parts, None));
                let row = &result.description["records"][parts.len() - 1];
                assert_eq!(row["encoding"], "opaque");
                assert!(row["decoded"].is_null());
                assert_eq!(artifact(&directory, row, "raw_path"), simulation);
            }
        }
    }

    #[test]
    fn dynamic_isp_requires_complete_consistent_headers_in_every_block() {
        let mut blocks = vec![0; 440];
        for (index, block) in blocks.as_chunks_mut::<220>().0.iter_mut().enumerate() {
            block[..3].copy_from_slice(&[2, 220, 0]);
            block[3] = index as u8;
            block[7] = 4;
        }
        let (directory, result) = extract(&v3(&[(27, 0, &blocks)], None));
        let row = &result.description["records"][0];
        assert_eq!(row["encoding"], "dynamic_isp");
        assert_eq!(row["decoded"]["block_count"], 2);
        assert_eq!(row["decoded"]["opaque_bytes_per_block"], 209);
        assert_eq!(artifact(&directory, row, "raw_path"), blocks);

        let check_opaque = |bytes: &[u8]| {
            let (directory, result) = extract(&v3(&[(27, 0, bytes)], None));
            let row = &result.description["records"][0];
            assert_eq!(row["encoding"], "opaque");
            assert!(row["decoded"].is_null());
            assert_eq!(artifact(&directory, row, "raw_path"), bytes);
        };
        check_opaque(&blocks[..10]);
        check_opaque(&blocks[..439]);
        for index in [0, 1, 7, 220, 221, 227] {
            let mut corrupt = blocks.clone();
            corrupt[index] ^= 1;
            check_opaque(&corrupt);
        }
    }

    #[test]
    fn malformed_x6_auxiliary_layouts_preserve_their_raw_payloads() {
        let metadata = b"\x12\x0bInsta360 X6";
        let aaa = vec![0; 96];
        // Repeated counter breaks the X6 simulation layout; repeated clocks
        // break the AE flicker timeline. The ISP headers claim other sizes.
        let sim = vec![0; 4096];
        let dynamic = vec![0; 1344];
        let mut static_isp = vec![0; 1000];
        static_isp[..3].copy_from_slice(&[1, 232, 3]);
        static_isp[7] = 6;
        let flicker = [0; 18];
        let parts: &[(u8, u8, &[u8])] = &[
            (1, 1, metadata),
            (9, 0, &aaa),
            (11, 0, &sim),
            (27, 0, &dynamic),
            (28, 0, &static_isp),
            (29, 0, &flicker),
        ];
        let (directory, result) = extract(&v3(parts, Some(&[0, 1, 2, 3, 4, 5])));
        let records = result.description["records"].as_array().unwrap();
        assert_eq!(records[1]["encoding"], "aaa");
        for (record, (_, _, source)) in records[2..].iter().zip(&parts[2..]) {
            assert!(record["decoded"].is_null());
            assert_eq!(artifact(&directory, record, "raw_path"), *source);
        }
    }

    #[test]
    fn unboxed_indexed_tail_preserves_exact_offsets_records_and_directory() {
        let bytes = unboxed_v3(&[(0xfe, 8, b"first"), (0xfe, 9, b"second")], Some(&[1, 0]));
        let (directory, result) = extract(&bytes);
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
        let trailer = &result.description["trailer"];
        assert_eq!(trailer["valid"], true);
        assert_eq!(trailer["framing"], "v3_indexed");
        assert_eq!(trailer["offset"], prefix().len());
        assert_eq!(trailer["size"], bytes.len() - prefix().len());
        assert_eq!(
            artifact(&directory, trailer, "raw_path"),
            &bytes[prefix().len()..]
        );
        let records = result.description["records"].as_array().unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["offset"], prefix().len());
        assert_eq!(records[1]["offset"], prefix().len() + b"first".len() + 6);
        assert_eq!(records[0]["directory_index"], 1);
        assert_eq!(records[1]["directory_index"], 0);
        assert_eq!(artifact(&directory, &records[0], "raw_path"), b"first");
        assert_eq!(artifact(&directory, &records[1], "raw_path"), b"second");
        let index_start = bytes.len() - 72 - 6 - 20;
        assert_eq!(
            artifact(&directory, &trailer["directory"], "raw_path"),
            &bytes[index_start..index_start + 20]
        );
        let boxes = result.description["boxes"].as_array().unwrap();
        assert_eq!(boxes.len(), 3);
        assert!(boxes.iter().all(|item| item["type"] != "inst"));
        assert!(!result
            .files
            .iter()
            .any(|path| path == Path::new("container/unparsed.bin")));
    }

    #[test]
    fn unboxed_sequential_and_empty_tails_are_valid() {
        for (bytes, framing, count) in [
            (
                unboxed_v3(&[(0xfe, 8, b"opaque")], None),
                "v3_sequential",
                1,
            ),
            (unboxed_v3(&[], None), "v3_empty", 0),
            (unboxed_v3(&[], Some(&[])), "v3_indexed", 0),
        ] {
            let (directory, result) = extract(&bytes);
            assert!(result.warnings.is_empty(), "{:?}", result.warnings);
            assert_eq!(result.item_count, count);
            assert_eq!(result.description["trailer"]["valid"], true);
            assert_eq!(result.description["trailer"]["framing"], framing);
            assert_eq!(
                artifact(&directory, &result.description["trailer"], "raw_path"),
                &bytes[prefix().len()..]
            );
            assert_eq!(result.description["boxes"].as_array().unwrap().len(), 3);
        }
    }

    #[test]
    fn truncated_padded_wrapper_retains_the_header_and_padding_in_the_damaged_tail() {
        let mut bytes = v3(&[(0xfe, 8, b"opaque")], Some(&[0]));
        let start = prefix().len();
        bytes.splice(start + 8..start + 8, [0; 10]);
        bytes[start..start + 4].copy_from_slice(&18_u32.to_be_bytes());
        let (directory, extracted) = extract(&bytes);
        let trailer = &extracted.description["trailer"];
        assert_eq!(trailer["valid"], false);
        assert_eq!(trailer["offset"], start);
        assert_eq!(artifact(&directory, trailer, "raw_path"), &bytes[start..]);
        assert_eq!(extracted.item_count, 0);
    }

    #[test]
    fn damaged_unboxed_records_remain_invalid_and_preserve_the_raw_tail() {
        let duplicated = unboxed_v3(&[(0xfe, 8, b"opaque")], Some(&[0, 0]));
        let mut bad_footer = unboxed_v3(&[(0xfe, 8, b"opaque")], Some(&[0]));
        bad_footer[prefix().len() + b"opaque".len()] = 9;
        let mut leftover_prefix = unboxed_v3(&[(0xfe, 8, b"opaque")], None);
        leftover_prefix.insert(prefix().len(), 0xff);
        let size = (leftover_prefix.len() - prefix().len()) as u32;
        let length_offset = leftover_prefix.len() - 40;
        leftover_prefix[length_offset..length_offset + 4].copy_from_slice(&size.to_le_bytes());
        for bytes in [duplicated, bad_footer, leftover_prefix] {
            let (directory, result) = extract(&bytes);
            assert_eq!(result.description["trailer"]["valid"], false);
            assert_eq!(result.item_count, 0);
            assert!(!result.warnings.is_empty());
            assert_eq!(
                artifact(&directory, &result.description["trailer"], "raw_path"),
                &bytes[prefix().len()..]
            );
        }
    }

    #[test]
    fn unboxed_tail_inside_media_or_zero_size_box_is_not_a_valid_boundary() {
        let source = unboxed_v3(&[(0xfe, 8, b"opaque")], Some(&[0]));
        for size_zero in [false, true] {
            let mut bytes = boxed(b"mdat", &source[prefix().len()..]);
            if size_zero {
                bytes[..4].copy_from_slice(&0_u32.to_be_bytes());
            }
            let (directory, result) = extract(&bytes);
            assert_eq!(result.description["trailer"]["valid"], false);
            assert_eq!(result.item_count, 0);
            assert!(!result.warnings.is_empty());
            assert_eq!(
                artifact(&directory, &result.description["trailer"], "raw_path"),
                &bytes[8..]
            );
        }
    }

    #[test]
    fn optional_calibration_expansion_is_bounded_across_records_and_inputs() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let directory = tempdir().unwrap();
        let input = directory.path().join("input.insv");
        // One tag 145 extension, two empty children and one shooting-control message.
        let wire = [0x8a, 9, 4, 10, 0, 10, 0, 0xa2, 13, 2, 8, 5];
        let bytes = v3(&[(1, 1, &wire), (1, 1, &wire)], None);
        fs::write(&input, &bytes).unwrap();
        let cancel = AtomicBool::new(false);
        let mut callback = |_| {};
        let mut progress = ProgressTracker::new(&cancel, &mut callback, 2, bytes.len() as u64);
        let input = ExtractionInput::open(&input).unwrap();
        for (bytes, files) in [(wire.len() as u64, 20), (1024, 4)] {
            let mut budget = MetadataBudget {
                bytes,
                files,
                warned: false,
            };
            for eye in 0..2 {
                let output = directory.path().join(format!("eye-{eye}-{files}"));
                let result = extract_container_controlled(
                    &input,
                    &mut Artifacts::fixture(&output),
                    &mut progress,
                    &mut budget,
                )
                .unwrap();
                let records = result.description["records"].as_array().unwrap();
                assert_eq!(records.len(), 2);
                for (index, record) in records.iter().enumerate() {
                    assert_eq!(
                        fs::read(output.join(record["raw_path"].as_str().unwrap())).unwrap(),
                        wire
                    );
                    if eye == 0 && index == 0 {
                        assert_eq!(record["calibration"].as_array().unwrap().len(), 3);
                        assert_eq!(
                            record["decoded"]["metadata"]["capture_details"][0]["shooting_lut"]
                                ["contrast_level"],
                            5
                        );
                        assert_eq!(
                            fs::read(
                                output.join(record["calibration"][0]["path"].as_str().unwrap())
                            )
                            .unwrap(),
                            wire[3..7]
                        );
                    } else {
                        assert_eq!(record["metadata_expansion_limited"], true);
                        assert!(record.get("decoded").is_none());
                        assert!(record.get("calibration").is_none());
                    }
                }
                assert_eq!(result.warnings.len(), usize::from(eye == 0));
            }
        }
        cancel.store(true, Ordering::Relaxed);
        let output = directory.path().join("cancelled");
        let mut artifacts = Artifacts::fixture(&output);
        assert!(matches!(
            extract_container_controlled(
                &input,
                &mut artifacts,
                &mut progress,
                &mut MetadataBudget::default()
            ),
            Err(Error::Cancelled)
        ));
        assert!(fs::read_dir(output).unwrap().next().is_none());
    }

    #[test]
    fn thousands_of_empty_profiles_preserve_the_record_without_expanding_files() {
        // Field 145 holds 8192 empty length-delimited children (16384 bytes).
        let mut wire = vec![0x8a, 9, 0x80, 0x80, 1];
        wire.extend([10, 0].repeat(8192));
        let (directory, result) = extract(&v3(&[(1, 1, &wire)], Some(&[0])));
        let record = &result.description["records"][0];
        assert_eq!(record["metadata_expansion_limited"], true);
        assert_eq!(artifact(&directory, record, "raw_path"), wire);
        assert_eq!(result.warnings.len(), 1);
        assert!(!directory.path().join("output/calibration").exists());
    }

    #[test]
    fn sequential_tail_decodes_each_supported_metadata_record_and_preserves_unknown_formats() {
        let protobuf = [0x12, 2, b'X', b'5', 0x2a, 3, b'2', b'_', b'2'];
        let bytes = v3(
            &[
                (1, 1, &protobuf),
                (1, 2, br#"{"legacy":"camera"}"#),
                (1, 99, &protobuf),
            ],
            None,
        );
        let (directory, result) = extract(&bytes);
        assert_eq!(result.description["trailer"]["framing"], "v3_sequential");
        assert_eq!(result.item_count, 3);
        let records = result.description["records"].as_array().unwrap();
        assert_eq!(records[0]["decoded"]["metadata"]["camera_name"], "X5");
        assert_eq!(records[1]["decoded"]["metadata"]["legacy"], "camera");
        assert!(records[2].get("decoded").is_none());
        let calibration = &records[0]["calibration"][0];
        assert_eq!(artifact(&directory, calibration, "path"), b"2_2");
        assert_eq!(result.warnings.len(), 1);
        assert!(result.warnings[0].contains("unsupported format 99"));
    }

    #[test]
    fn genuine_v2_json_and_gyro_wrapper_are_extracted_without_v3_assumptions() {
        let nested = [8, 42, 16, 1, 24, 3, 32, 2, 58, 3, 0xaa, 0xbb, 0xcc];
        let mut wrapper = vec![10, nested.len() as u8];
        wrapper.extend(nested);
        let bytes = v2(br#"{"camera":"Nano","opaque":[1,2]}"#, Some(&wrapper));
        let (directory, result) = extract(&bytes);
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
        assert_eq!(result.item_count, 2);
        assert_eq!(result.description["trailer"]["version"], 2);
        assert_eq!(result.description["trailer"]["valid"], true);
        assert_eq!(result.description["boxes"].as_array().unwrap().len(), 3);
        let records = &result.description["records"];
        assert_eq!(records[0]["decoded"]["metadata"]["camera"], "Nano");
        assert_eq!(artifact(&directory, &records[1], "raw_path"), wrapper);
        let envelope = &records[1]["decoded"]["envelope"]["envelopes"][0];
        assert_eq!(envelope["time_offset"], 42);
        assert_eq!(envelope["declared_sample_count"], 3);
        assert_eq!(
            artifact(&directory, &envelope["samples"][0], "raw_path"),
            [0xaa, 0xbb, 0xcc]
        );
        assert_eq!(
            artifact(&directory, &result.description["trailer"], "raw_path"),
            &bytes[prefix().len()..]
        );
    }

    #[test]
    fn v2_without_gyro_and_malformed_json_keep_original_payloads() {
        for metadata in [br#"{"valid":true}"#.as_slice(), b"not JSON"] {
            let bytes = v2(metadata, None);
            let (directory, result) = extract(&bytes);
            assert_eq!(result.item_count, 1);
            assert_eq!(result.description["trailer"]["valid"], true);
            assert_eq!(
                artifact(&directory, &result.description["records"][0], "raw_path"),
                metadata
            );
            assert_eq!(result.warnings.is_empty(), metadata.starts_with(b"{"));
        }
    }

    #[test]
    fn overlapping_duplicate_directory_ranges_are_rejected_but_raw_tail_survives() {
        let bytes = v3(&[(0x7f, 2, b"private")], Some(&[0, 0]));
        let (directory, result) = extract(&bytes);
        assert_eq!(result.description["trailer"]["valid"], false);
        assert_eq!(result.item_count, 0);
        assert!(result
            .warnings
            .iter()
            .any(|warning| warning.contains("duplicate")));
        assert_eq!(
            artifact(&directory, &result.description["trailer"], "raw_path"),
            &bytes[prefix().len()..]
        );
    }

    #[test]
    fn indexed_record_cannot_overlap_directory_even_with_matching_footer() {
        let mut bytes = v3(&[(8, 8, b"")], Some(&[0]));
        let directory_start = prefix().len() + 8 + 6;
        // Make the entry point at its own first bytes. A matching footer lives
        // inside the directory, but that cannot turn directory bytes into data.
        bytes[directory_start..directory_start + 2].copy_from_slice(&[8, 8]);
        bytes[directory_start + 2..directory_start + 6].copy_from_slice(&0_u32.to_le_bytes());
        bytes[directory_start + 6..directory_start + 10].copy_from_slice(&6_u32.to_le_bytes());
        let (_, result) = extract(&bytes);
        assert_eq!(result.item_count, 0);
        assert_eq!(result.description["trailer"]["valid"], false);
        assert!(result
            .warnings
            .iter()
            .any(|warning| warning.contains("overlaps the directory")));
    }

    #[test]
    fn directory_marker_requires_both_bytes_and_empty_tails_are_valid() {
        let (_, sequential) = extract(&v3(&[(0, 3, b"opaque control extension")], None));
        assert_eq!(
            sequential.description["trailer"]["framing"],
            "v3_sequential"
        );
        assert_eq!(sequential.item_count, 1);
        for bytes in [v3(&[], Some(&[])), v3(&[], None)] {
            let (_, result) = extract(&bytes);
            assert!(result.warnings.is_empty(), "{:?}", result.warnings);
            assert_eq!(result.description["trailer"]["valid"], true);
            assert_eq!(result.item_count, 0);
        }
    }

    #[test]
    fn wrong_version_never_enters_v3_parser() {
        let mut bytes = v3(&[(1, 1, &[0x12, 2, b'X', b'5'])], None);
        let version_offset = bytes.len() - 36;
        bytes[version_offset..version_offset + 4].copy_from_slice(&259_u32.to_le_bytes());
        let (_, result) = extract(&bytes);
        assert_eq!(result.description["trailer"]["version"], 259);
        assert_eq!(result.description["trailer"]["valid"], false);
        assert_eq!(result.item_count, 0);
        assert!(result
            .warnings
            .iter()
            .any(|warning| warning.contains("Unsupported ExtraInfo version 259")));
    }

    #[test]
    fn tail_candidate_inside_media_payload_is_not_a_valid_top_level_inst() {
        let tail = v3(&[(0x7f, 1, b"private")], None);
        let bytes = boxed(b"mdat", &tail[prefix().len()..]);
        let (directory, result) = extract(&bytes);
        assert_eq!(result.description["trailer"]["valid"], false);
        assert_eq!(result.item_count, 0);
        assert!(result
            .warnings
            .iter()
            .any(|warning| warning.contains("top-level inst")));
        assert_eq!(
            artifact(&directory, &result.description["trailer"], "raw_path"),
            &bytes[8..]
        );
    }

    #[test]
    fn impossible_terminal_lengths_remain_bounded_and_preserve_available_bytes() {
        for mut bytes in [v2(b"{}", None), v3(&[(1, 2, b"{}")], None)] {
            let length_offset = bytes.len() - 40;
            bytes[length_offset..length_offset + 4].copy_from_slice(&u32::MAX.to_le_bytes());
            let (directory, result) = extract(&bytes);
            assert_eq!(result.description["trailer"]["valid"], false);
            assert_eq!(result.item_count, 0);
            assert!(!result.warnings.is_empty());
            assert_eq!(
                artifact(&directory, &result.description["trailer"], "raw_path"),
                &bytes[length_offset..]
            );
        }
    }

    #[test]
    fn sequential_prefix_garbage_is_rejected() {
        let mut bytes = v3(&[(0x70, 0x71, b"x")], None);
        let payload_start = prefix().len() + 8;
        // Insert one unexplained byte and repair outer sizes, preserving the
        // valid last record. The backward walk must consume the entire region.
        bytes.insert(payload_start, 0xff);
        let inst_size = (bytes.len() - prefix().len()) as u32;
        bytes[prefix().len()..prefix().len() + 4].copy_from_slice(&inst_size.to_be_bytes());
        let extra_offset = bytes.len() - 40;
        bytes[extra_offset..extra_offset + 4].copy_from_slice(&(inst_size - 8).to_le_bytes());
        let (_, result) = extract(&bytes);
        assert_eq!(result.description["trailer"]["valid"], false);
        assert_eq!(result.item_count, 0);
    }

    #[test]
    fn damaged_v2_gyro_length_does_not_become_an_empty_gyro_record() {
        let mut bytes = v2(b"{}", Some(b"opaque"));
        let gyro_header = prefix().len() + b"opaque".len();
        bytes[gyro_header..gyro_header + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        let (_, result) = extract(&bytes);
        assert_eq!(result.description["trailer"]["valid"], false);
        assert_eq!(result.item_count, 1);
        assert_eq!(result.description["records"][0]["region"], "metadata");
        assert!(result
            .warnings
            .iter()
            .any(|warning| warning.contains("V2 gyro length")));
    }

    #[test]
    fn incomplete_tail_and_unrecognized_box_types_are_preserved_without_path_injection() {
        let mut bytes = prefix();
        bytes.extend(boxed(b"../\\", b"unknown"));
        bytes.extend(b"broken!");
        let (directory, result) = extract(&bytes);
        let boxes = result.description["boxes"].as_array().unwrap();
        assert_eq!(boxes[3]["type_hex"], "2e2e2f5c");
        assert_eq!(
            artifact(&directory, &boxes[3], "raw_path"),
            boxed(b"../\\", b"unknown")
        );
        assert_eq!(
            fs::read(directory.path().join("output/container/unparsed.bin")).unwrap(),
            b"broken!"
        );
        assert!(result.description["trailer"].is_null());
    }

    #[test]
    fn extended_boxes_are_preserved_and_copy_spans_multiple_buffers() {
        let mut bytes = prefix();
        let payload = vec![0xad; COPY_BUFFER_SIZE * 2 + 7];
        let mut extended = 1_u32.to_be_bytes().to_vec();
        extended.extend(b"uuid");
        extended.extend(((payload.len() + 16) as u64).to_be_bytes());
        extended.extend(&payload);
        bytes.extend(&extended);
        let (directory, result) = extract(&bytes);
        assert_eq!(
            artifact(&directory, &result.description["boxes"][3], "raw_path"),
            extended
        );
        assert_eq!(result.description["boxes"][3]["header_size"], 16);
    }
}
