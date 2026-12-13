//! V2 has two independent raw regions. Neither is a numbered V3 record.

use super::{le_u32, Error, InsvMetadata, Result};
use serde::Serialize;

pub(crate) const GYRO_MAGIC: &[u8; 32] = b"9c792b1ac55c40418d36ffb0d1d16b58";

/// Byte range of the optional V2 PBExtraData envelope, excluding its header.
/// This is not a flat V3 motion record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct V2Gyro {
    pub offset: u64,
    pub size: u64,
}

/// Keep the declared limits even for damaged gyro payloads so extraction can
/// preserve a recognized header when it cannot trust the declared length.
pub(crate) struct V2Layout {
    pub metadata_start: u64,
    pub gyro_header: Option<(u64, u64)>,
}

impl V2Layout {
    pub fn read(
        file_size: u64,
        metadata_size: u64,
        mut read: impl FnMut(u64, usize) -> Result<Vec<u8>>,
    ) -> Result<Self> {
        let metadata_start = file_size
            .checked_sub(40)
            .and_then(|end| end.checked_sub(metadata_size))
            .ok_or_else(|| Error::InvalidMedia("V2 metadata length exceeds the file".into()))?;
        let mut gyro_header = None;
        if let Some(offset) = metadata_start.checked_sub(44) {
            let bytes = read(offset, 44)?;
            if &bytes[12..] == GYRO_MAGIC {
                gyro_header = Some((offset, u64::from(le_u32(&bytes[..4]))));
            }
        }
        Ok(Self {
            metadata_start,
            gyro_header,
        })
    }

    pub fn gyro(&self) -> Result<Option<V2Gyro>> {
        self.gyro_header
            .map(|(header, size)| {
                let offset = header.checked_sub(size).ok_or_else(|| {
                    Error::InvalidMedia(
                        "V2 gyro length exceeds the bytes preceding its header".into(),
                    )
                })?;
                Ok(V2Gyro { offset, size })
            })
            .transpose()
    }
}

pub(super) fn parse_json(bytes: &[u8]) -> Result<InsvMetadata> {
    let json: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|_| Error::InvalidMedia("invalid INSV JSON metadata".into()))?;
    // No JSON recording in the corpus establishes equivalence between
    // these JSON keys and the fields used to select geometry and timing.
    Ok(InsvMetadata {
        json_metadata: Some(json),
        ..Default::default()
    })
}
