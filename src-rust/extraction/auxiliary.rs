//! Auxiliary records in indexed ExtraInfo. Offsets in this description
//! are relative to the indicated raw record; no image plane is transcoded.

use super::{Extractor, Record};
use crate::profile::recordings::{AuxiliaryLayout, RowClock};
use crate::{error::io_error, Error, Result};
use serde_json::{json, Value};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(
        bytes[offset..offset + 4]
            .try_into()
            .expect("validated record header"),
    )
}

fn invalid(message: &str) -> Error {
    Error::InvalidMedia(message.into())
}

impl Extractor<'_, '_> {
    pub(super) fn auxiliary_details(
        &mut self,
        layout: AuxiliaryLayout,
        index: usize,
        record: &Record,
        records: &[Record],
    ) -> Result<Option<(&'static str, Value)>> {
        match (record.id, record.format) {
            (2, 0) if record.size >= 40 => {
                let header = self.read(record.offset, 40)?;
                let width = word(&header, 16);
                let height = word(&header, 20);
                if word(&header, 0) != 1
                    || word(&header, 8) != 1
                    || !layout.thumbnail_variants.contains(&word(&header, 12))
                    || header[24..].iter().any(|b| *b != 0)
                {
                    return Ok(None);
                }
                let pixels = u64::from(width) * u64::from(height);
                if u64::from(word(&header, 4)) != record.size
                    || width == 0
                    || height == 0
                    || !width.is_multiple_of(2)
                    || !height.is_multiple_of(2)
                    || record.size - 40 != pixels.saturating_add(pixels / 2)
                {
                    return Err(invalid("inconsistent thumbnail dimensions or length"));
                }
                Ok(Some((
                    "nv12_thumbnail",
                    json!({"width":width,"height":height,"stride":width,
                    "pixel_format":"nv12","data_offset":40,"chroma_offset":40+pixels,"size":record.size-40}),
                )))
            }
            (9, 0) if record.size > 0 && record.size.is_multiple_of(48) => {
                let path = PathBuf::from(format!("metadata/record-{index:04}-aaa.jsonl"));
                let mut input = record_reader(&self.file, record);
                let mut output = BufWriter::new(self.output.create(&path)?);
                let mut row = [0; 48];
                for _ in 0..record.size / 48 {
                    self.progress.copied(0)?;
                    input
                        .read_exact(&mut row)
                        .map_err(|e| io_error(self.input, e))?;
                    let luma = word(&row, 16);
                    let ev = f32::from_bits(word(&row, 4));
                    let exposure = f32::from_bits(word(&row, 8));
                    let additional_words: [u32; 7] =
                        std::array::from_fn(|n| word(&row, 20 + 4 * n));
                    let sample = json!({
                        "timestamp": word(&row, 0),
                        "ev_target": ev,
                        "exposure_time": exposure,
                        "data_stat": word(&row, 12),
                        "luma_weight_grid": luma & 127,
                        "luma_weight_y": (luma >> 7) & 127,
                        "sum_weight_y": (luma >> 14) & 31,
                        "iso": ((luma >> 19) * 100) >> 6,
                        "additional_words": additional_words,
                    });
                    writeln!(output, "{sample}")
                        .map_err(|e| io_error(self.output.root.join(&path), e))?;
                }
                output
                    .flush()
                    .map_err(|e| io_error(self.output.root.join(&path), e))?;
                drop(output);
                self.output.finish(&path)?;
                self.files.push(path.clone());
                Ok(Some((
                    "aaa",
                    json!({"path":path,"sample_count":record.size/48,"stride":48}),
                )))
            }
            (10, 0) if record.size <= 65536 => {
                let bytes = self.read(record.offset, record.size as usize)?;
                Ok(anchor_groups(&bytes)?.map(|groups| ("anchors", json!({ "groups": groups }))))
            }
            (11, 0) if record.size > 0 => {
                let stride = layout.simulation_stride as u64;
                if !record.size.is_multiple_of(stride) {
                    return Ok(None);
                }
                let count = record.size / stride;
                // Qualify the observed simulation-row layout against its matching
                // AAA clock. A coincidental record length isn't sufficient.
                let Some(aaa) = records
                    .iter()
                    .find(|r| r.id == 9 && r.format == 0 && r.size == 48 * count)
                else {
                    return Ok(None);
                };
                let mut analysis_rows = record_reader(&self.file, aaa);
                let mut simulation_rows = record_reader(&self.file, record);
                let mut sample = [0; 48];
                let mut simulation = vec![0; stride as usize];
                let mut first_counter = None;
                for index in 0..count {
                    self.progress.copied(0)?;
                    analysis_rows
                        .read_exact(&mut sample)
                        .map_err(|e| io_error(self.input, e))?;
                    simulation_rows
                        .read_exact(&mut simulation)
                        .map_err(|e| io_error(self.input, e))?;
                    if let RowClock::CounterAt(offset) = layout.simulation_clock {
                        // This X6 profile carries consecutive row numbers
                        // instead of the X4/X5 leading AAA timestamp.
                        let counter = u64::from(word(&simulation, offset));
                        if counter != *first_counter.get_or_insert(counter) + index {
                            return Ok(None);
                        }
                    } else if sample[..4] != simulation[..4] {
                        return Ok(None);
                    }
                }
                if let (Some(first), RowClock::CounterAt(offset)) =
                    (first_counter, layout.simulation_clock)
                {
                    return Ok(Some((
                        "aaa_simulation",
                        json!({
                            "stride":stride,"sample_count":count,"counter_offset":offset,
                            "counter_encoding":"u32le","first_counter":first,
                            "opaque_bytes_per_sample":stride-4
                        }),
                    )));
                }
                Ok(Some((
                    "aaa_simulation",
                    json!({"stride":stride,"sample_count":count,"timestamp_offset":0,"timestamp_encoding":"u32le","opaque_bytes_per_sample":stride-4}),
                )))
            }
            (22, 0) if record.size >= 36 => {
                let header = self.read(record.offset, 36)?;
                let declared = word(&header, 16);
                if word(&header, 0) != 1 || word(&header, 8) != 1 || declared > 3 {
                    return Ok(None);
                }
                if u64::from(word(&header, 4)) != record.size {
                    return Err(invalid("inconsistent shell record length"));
                }
                let mut offset = 36;
                let mut frames = Vec::new();
                while offset < record.size && frames.len() < 4 {
                    if record.size - offset < 28 {
                        return Err(invalid("truncated shell image header"));
                    }
                    let image_header = self.read(record.offset + offset, 28)?;
                    let width = word(&image_header, 0);
                    let height = word(&image_header, 4);
                    let bytes = u64::from(word(&image_header, 13));
                    let pixels = u64::from(width) * u64::from(height);
                    if width == 0
                        || height == 0
                        || !width.is_multiple_of(2)
                        || !height.is_multiple_of(2)
                        || word(&image_header, 8) != width
                        || bytes != pixels.saturating_add(pixels / 2)
                        || bytes > record.size - offset - 28
                    {
                        return Ok(None);
                    }
                    offset += 28;
                    frames.push(json!({"width":width,"height":height,"stride":width,"pixel_format":"nv12","data_offset":offset,"size":bytes}));
                    offset += bytes;
                }
                if offset != record.size || frames.len() < declared as usize {
                    return Ok(None);
                }
                Ok(Some((
                    "shell_recognition_images",
                    json!({"declared_images":declared,"images":frames}),
                )))
            }
            (27 | 28, 0) => self.isp_blocks(layout, record),
            (29, 0) if layout.ae_flicker && record.size > 0 && record.size.is_multiple_of(9) => {
                let mut input = record_reader(&self.file, record);
                let mut row = [0; 9];
                let mut first = None;
                let mut last = None;
                let mut nonzero = 0_u64;
                for _ in 0..record.size / 9 {
                    self.progress.copied(0)?;
                    input
                        .read_exact(&mut row)
                        .map_err(|e| io_error(self.input, e))?;
                    let timestamp =
                        u64::from_le_bytes(row[..8].try_into().expect("eight-byte timestamp"));
                    if last.is_some_and(|previous| timestamp <= previous) {
                        return Ok(None);
                    }
                    first.get_or_insert(timestamp);
                    last = Some(timestamp);
                    nonzero += u64::from(row[8] != 0);
                }
                Ok(Some((
                    "ae_flicker",
                    json!({
                        "sample_count":record.size/9,"stride":9,"timestamp_offset":0,
                        "timestamp_encoding":"u64le","timestamp_unit":"microseconds",
                        "state_offset":8,"first_timestamp":first,"last_timestamp":last,"nonzero_samples":nonzero
                    }),
                )))
            }
            _ => Ok(None),
        }
    }

    fn isp_blocks(
        &mut self,
        layout: AuxiliaryLayout,
        record: &Record,
    ) -> Result<Option<(&'static str, Value)>> {
        // Unaligned fields and lengths measured across the original blocks.
        // The ISP coefficient tables following these headers are proprietary.
        let Some(spec) = layout.isp.iter().find(|spec| spec.record == record.id) else {
            return Ok(None);
        };
        let (kind, stride, variant) = (spec.kind, spec.stride, spec.variant);
        if record.size == 0
            || !record.size.is_multiple_of(stride)
            || (kind == 1 && record.size != stride)
        {
            return Ok(None);
        }
        let count = record.size / stride;
        for i in 0..count {
            self.progress.copied(0)?;
            let header = self.read(record.offset + i * stride, 11)?;
            if header[0] != kind
                || u64::from(u16::from_le_bytes([header[1], header[2]])) != stride
                || word(&header, 7) != variant
            {
                return Ok(None);
            }
        }
        Ok(Some((
            if record.id == 27 {
                "dynamic_isp"
            } else {
                "static_isp"
            },
            json!({
                "kind":kind,"block_count":count,"block_size":stride,
                "header_size":11,"word_offset":3,"variant":variant,"opaque_bytes_per_block":stride-11
            }),
        )))
    }
}

// AAA and simulation rows are interleaved by one extractor. Reposition the
// original handle on each buffer refill, since cloned files share a cursor.
struct RecordCursor<'a> {
    file: &'a File,
    offset: u64,
}

impl Read for RecordCursor<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.file.seek(SeekFrom::Start(self.offset))?;
        let read = self.file.read(buffer)?;
        self.offset += read as u64;
        Ok(read)
    }
}

fn record_reader<'a>(file: &'a File, record: &Record) -> impl Read + 'a {
    let cursor = RecordCursor {
        file,
        offset: record.offset,
    };
    BufReader::new(cursor.take(record.size))
}

fn anchor_groups(bytes: &[u8]) -> Result<Option<Vec<Value>>> {
    let mut rest = bytes;
    let mut groups = Vec::new();
    while !rest.is_empty() {
        let header = rest
            .get(..5)
            .ok_or_else(|| invalid("truncated anchor header"))?;
        let kind = header[0];
        let count = word(header, 1);
        let stride = match kind {
            2 | 18 => 16,
            1 | 3 | 4 | 16 | 17 => 8,
            _ => return Ok(None),
        };
        let length = usize::try_from(u64::from(count) * stride as u64)
            .map_err(|_| invalid("anchor list is too large"))?;
        let values = rest[5..]
            .get(..length)
            .ok_or_else(|| invalid("truncated anchor timestamps"))?;
        let stamps: Vec<Vec<u64>> = values
            .chunks_exact(stride)
            .map(|entry| {
                entry
                    .chunks_exact(8)
                    .map(|v| u64::from_le_bytes(v.try_into().expect("timestamp width")))
                    .collect()
            })
            .collect();
        groups.push(json!({"type":kind,"timestamps":stamps}));
        rest = &rest[5 + length..];
    }
    Ok(Some(groups))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counted_anchors_validate_the_type_and_entire_entry_before_reading() {
        let mut bytes = vec![1, 1, 0, 0, 0];
        bytes.extend_from_slice(&13_u64.to_le_bytes());
        bytes.extend_from_slice(&[18, 1, 0, 0, 0]);
        bytes.extend_from_slice(&40_u64.to_le_bytes());
        bytes.extend_from_slice(&60_u64.to_le_bytes());
        let groups = anchor_groups(&bytes).unwrap().unwrap();
        assert_eq!(groups[0]["timestamps"], json!([[13]]));
        assert_eq!(groups[1]["timestamps"], json!([[40, 60]]));
        assert!(anchor_groups(&bytes[..bytes.len() - 1]).is_err());
        assert!(anchor_groups(&[1, 255, 255, 255, 255]).is_err());
        bytes[13] = 99;
        assert!(anchor_groups(&bytes).unwrap().is_none());
    }
}
