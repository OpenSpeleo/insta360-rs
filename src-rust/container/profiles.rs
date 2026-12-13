//! Field 145 is a recording extension outside Studio's ExtraMetadata descriptor.
//! Preserve its wire groups independently of the compatibility name list.

use super::{protobuf_fields, EmbeddedProfile, InsvMetadata, ProtobufValue, MAX_PROTOBUF_FIELDS};
use serde::Serialize;

/// One length-delimited child of a field-145 extension, in wire order.
/// The enclosing extension and submessage are available verbatim, including
/// unknown fields and repeated names. Group numbers are local to this extension.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ProfileEntry<'a> {
    pub extension_index: usize,
    pub group: u32,
    pub name: Option<&'a str>,
    /// Observed group-2 value. No projection or unit is inferred.
    pub scalar: Option<f64>,
    pub payload: &'a [u8],
}

impl InsvMetadata {
    /// Inspect every named or opaque child without deduplicating by name.
    /// A malformed container remains available through `profile_extensions`.
    pub fn profile_entries(&self) -> impl Iterator<Item = ProfileEntry<'_>> {
        self.profile_extensions
            .iter()
            .enumerate()
            .flat_map(|(extension_index, raw)| {
                protobuf_fields(raw)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(move |field| {
                        let ProtobufValue::Bytes(payload) = field.value else {
                            return None;
                        };
                        let (name, scalar) = descriptor(payload).unwrap_or_default();
                        Some(ProfileEntry {
                            extension_index,
                            group: field.number,
                            name,
                            scalar: if field.number == 2 { scalar } else { None },
                            payload,
                        })
                    })
            })
    }

    pub(super) fn collect_profiles(&mut self) -> crate::Result<()> {
        // Preserve the established probe API, which exposes one recognized
        // name per profile. A scalar can never replace its polynomial.
        let mut names = std::collections::BTreeMap::new();
        for (index, entry) in self.profile_entries().enumerate() {
            if index == MAX_PROTOBUF_FIELDS {
                return Err(crate::Error::InvalidMedia(
                    "too many optical profile entries".into(),
                ));
            }
            if let Some(name) = entry.name.filter(|name| is_known_profile(name)) {
                if matches!(entry.group, 1 | 3) {
                    names.entry(name).or_insert(entry.payload);
                }
            }
        }
        self.profiles = names
            .into_iter()
            .map(|(name, payload)| EmbeddedProfile {
                name: name.to_owned(),
                payload: payload.to_vec(),
            })
            .collect();
        Ok(())
    }
}

fn descriptor(payload: &[u8]) -> Option<(Option<&str>, Option<f64>)> {
    if payload.len() > 4096 {
        return None;
    }
    let mut name = None;
    let mut scalar = None;
    let mut count = 0;
    for field in protobuf_fields(payload).ok()? {
        match (field.number, field.value) {
            (1, ProtobufValue::Bytes(raw)) if name.is_none() && !raw.is_empty() => {
                name = Some(std::str::from_utf8(raw).ok()?);
            }
            (1, _) => return None,
            (2, value) => {
                count += 1;
                if let ProtobufValue::Fixed64(bits) = value {
                    scalar = Some(f64::from_bits(bits)).filter(|v| v.is_finite());
                }
            }
            _ => {}
        }
    }
    Some((name, scalar.filter(|_| count == 1)))
}

fn is_known_profile(value: &str) -> bool {
    matches!(
        value,
        "bare"
            | "BareUnderwater"
            | "ProtectorA"
            | "ProtectorS"
            | "ProtectorAS"
            | "InvisibleDiveWater"
            | "InvisibleDiveAir"
            | "ND16"
            | "ND32"
            | "ND64"
            | "invisibleDive"
            | "heat_bare"
            | "heat_protector"
    )
}
