//! Exposure records shared by file stabilization, motion observations and archives.

use std::io::{Read, Seek};

use crate::container::{InsvMetadata, RecordInfo, VideoPtsMapType};
use crate::telemetry::{CameraExposureSample, ExposureClockDecoder};
use crate::{Error, InsvReader, Result};

const MAX_EXPOSURE_BYTES: u64 = 10_000_000 * 16;
const TRIM_HEADER_SIZE: usize = 28;

/// Frame counts to skip after finding each full-resolution first-frame anchor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TrimOffsets {
    pub primary: Option<usize>,
    pub secondary: Option<usize>,
}

impl TrimOffsets {
    fn read<R: Read + Seek>(reader: &mut InsvReader<R>, records: &[RecordInfo]) -> Result<Self> {
        let Some(record) = unique_record(records, 61)? else {
            return Ok(Self::default());
        };
        if record.size < TRIM_HEADER_SIZE as u64 {
            return Err(Error::InvalidMedia("truncated trim exposure offset".into()));
        }
        let data = reader.read_exact_at(record.offset, TRIM_HEADER_SIZE)?;
        if !data.starts_with(b"TEO1") {
            return Err(Error::MissingCapability(
                "unsupported trim exposure header".into(),
            ));
        }
        let version = u16::from_le_bytes([data[4], data[5]]);
        if version != 1 {
            return Err(Error::MissingCapability(format!(
                "unsupported trim exposure offset version {version}"
            )));
        }
        let mask = u16::from_le_bytes([data[6], data[7]]);
        let offset_for = |bit: u16, offset: usize| {
            let value = i32::from_le_bytes(
                data[offset..offset + 4]
                    .try_into()
                    .expect("checked trim header"),
            );
            usize::try_from(value).ok().filter(|_| mask & bit != 0)
        };
        // Bits 2 and 3 refer to proxy channels 52 and 54.
        Ok(Self {
            primary: offset_for(1, 8),
            secondary: offset_for(2, 12),
        })
    }
}

#[derive(Default)]
pub(crate) struct ExposureTracks {
    pub primary: Vec<CameraExposureSample>,
    pub secondary: Option<Vec<CameraExposureSample>>,
    pub trim: TrimOffsets,
    pub discarded: [usize; 2],
}

impl ExposureTracks {
    pub fn read<R: Read + Seek>(
        reader: &mut InsvReader<R>,
        records: &[RecordInfo],
        metadata: &InsvMetadata,
        include_secondary: bool,
    ) -> Result<Self> {
        let trim = if metadata.video_pts_map_type == Some(VideoPtsMapType::ReadingInExposureFile) {
            TrimOffsets::read(reader, records)?
        } else {
            TrimOffsets::default()
        };
        let mut read = |record| -> Result<_> {
            let mut decoder = ExposureClockDecoder::new(metadata)?;
            let data = reader.read_record_payload(record, MAX_EXPOSURE_BYTES)?;
            let samples = decoder.decode_chunk(&data)?;
            Ok((samples, decoder.discarded()))
        };
        let primary = unique_record(records, 4)?
            .ok_or_else(|| Error::MissingCapability("missing primary exposure record".into()))?;
        let (primary, dropped_primary) = read(primary)?;
        let (secondary, dropped_secondary) = if include_secondary {
            match unique_record(records, 12)? {
                Some(record) => {
                    let (samples, discarded) = read(record)?;
                    (Some(samples), discarded)
                }
                None => (None, 0),
            }
        } else {
            (None, 0)
        };
        Ok(Self {
            primary,
            secondary,
            trim,
            discarded: [dropped_primary, dropped_secondary],
        })
    }
}

pub(crate) fn unique_record(records: &[RecordInfo], id: u8) -> Result<Option<&RecordInfo>> {
    let mut records = records.iter().filter(|record| record.id == id);
    let first = records.next();
    if records.next().is_some() {
        return Err(Error::InvalidMedia(format!(
            "duplicate telemetry record {id} is ambiguous"
        )));
    }
    if let Some(record) = first {
        if record.format != 0 {
            return Err(Error::MissingCapability(format!(
                "telemetry record {id} has unsupported format {}",
                record.format
            )));
        }
    }
    Ok(first)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::telemetry::decode_camera_exposure_record;
    use crate::timing::ExposureTimeline;

    fn reader(records: &[(u8, u8, &[u8])]) -> InsvReader<Cursor<Vec<u8>>> {
        let mut bytes = b"\x00\x00\x00\x0cftypisom".to_vec();
        let start = bytes.len();
        for &(id, format, data) in records {
            bytes.extend_from_slice(data);
            bytes.extend([format, id]);
            bytes.extend((data.len() as u32).to_le_bytes());
        }
        let size = bytes.len() - start + 72;
        bytes.extend([0; 32]);
        bytes.extend((size as u32).to_le_bytes());
        bytes.extend(3_u32.to_le_bytes());
        bytes.extend(b"8db42d694ccc418790edff439fe026bf");
        InsvReader::new(Cursor::new(bytes)).unwrap()
    }

    const HEADER: &[u8; 28] = &[
        b'T', b'E', b'O', b'1', 1, 0, 15, 0, 2, 0, 0, 0, 13, 1, 0, 0, 5, 0, 0, 0, 6, 0, 0, 0, 0, 0,
        0, 0,
    ];

    #[test]
    fn only_trim_record_61_controls_the_exposure_clock() {
        let read = |records: &[(u8, u8, &[u8])]| {
            let mut input = reader(records);
            let records = input.records()?;
            TrimOffsets::read(&mut input, &records)
        };
        assert_eq!(
            read(&[(61, 0, HEADER)]).unwrap(),
            TrimOffsets {
                primary: Some(2),
                secondary: Some(269),
            }
        );
        assert_eq!(read(&[(57, 0, HEADER)]).unwrap(), TrimOffsets::default());
        assert!(read(&[(61, 0, &[0; 28])]).is_err());

        let mut studio = HEADER.to_vec();
        studio.extend([9; 256]);
        studio[6] = 13; // A valid primary offset of zero. No secondary override.
        studio[8] = 0;
        assert_eq!(
            read(&[(57, 0, HEADER), (61, 0, &studio)]).unwrap(),
            TrimOffsets {
                primary: Some(0),
                secondary: None
            },
        );
        studio[8..12].fill(0xff);
        assert_eq!(read(&[(61, 0, &studio)]).unwrap(), TrimOffsets::default());
        assert!(read(&[(61, 0, HEADER), (61, 0, HEADER)]).is_err());
        assert!(read(&[(61, 0, &HEADER[..27])]).is_err());
        assert!(read(&[(61, 1, HEADER)]).is_err());
        studio[4] = 2;
        assert!(read(&[(61, 0, &studio), (57, 0, HEADER)]).is_err());
    }

    #[test]
    fn trim_indexes_the_compacted_clock_and_requires_full_video_coverage() {
        let mut data = Vec::new();
        for t in [-1_i64, 10, 10, 3, 8, 15, 21, 26] {
            data.extend(t.to_le_bytes());
            data.extend(0.01_f64.to_le_bytes());
        }
        let mut input = reader(&[(4, 0, &data), (61, 0, HEADER)]);
        let records = input.records().unwrap();
        let mut metadata = InsvMetadata {
            is_raw_gyro: Some(true),
            video_pts_map_type: Some(VideoPtsMapType::ReadingInExposureFile),
            ..InsvMetadata::default()
        };
        assert!(decode_camera_exposure_record(&data, &metadata).is_err());
        let tracks = ExposureTracks::read(&mut input, &records, &metadata, true).unwrap();
        assert_eq!(tracks.discarded, [3, 0]);
        assert_eq!(tracks.primary[0].timestamp_micros, -1);
        assert!(tracks.secondary.is_none());
        let timeline = |pts: &[i64]| {
            ExposureTimeline::with_trim(&tracks.primary, 10, pts, tracks.trim.primary)
        };
        let clock = timeline(&[20, 50]).unwrap();
        assert_eq!(clock.timestamp_micros_at_pts(20).unwrap(), 21.0);
        assert_eq!(clock.timestamp_micros_at_pts(50).unwrap(), 26.0);
        assert_eq!(clock.presentation_ns_at_camera_ns(10_000), None);
        assert_eq!(clock.presentation_ns_at_camera_ns(21_000), Some(0));
        assert_eq!(clock.presentation_ns_at_camera_ns(26_000), Some(30_000));
        assert!(timeline(&[20, 50, 80]).is_err());
        metadata.video_pts_map_type = Some(VideoPtsMapType::DecoderWithFirstFrameTimestamp);
        let tracks = ExposureTracks::read(&mut input, &records, &metadata, true).unwrap();
        assert_eq!(tracks.trim, TrimOffsets::default());
    }
}
