//! Recorded lens dispatch and alignment into Studio's inertial coordinate system.
use crate::{
    calibration::{parse_offset, CalibrationCandidate, OffsetSource},
    container::{EmbeddedOffset, InsvMetadata},
    profile::{lens_profile, lens_profiles_for_id},
    CameraModel, Error, Result,
};

/// The output of Studio's lens selector. This is independent of projector mounting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StudioGyro(u8);

/// Aligned vectors in Studio's stabilizer frame. Gravity points down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StudioAxes {
    pub gravity: [f64; 3],
    pub angular_velocity: [f64; 3],
}

impl StudioGyro {
    /// Resolve an unambiguous, valid primary source offset. Studio reads the
    /// current V1 field before current V6. An invalid primary can enter an
    /// AF-dependent path which this implementation cannot reproduce.
    pub fn from_metadata(metadata: &InsvMetadata) -> Result<Self> {
        if metadata.malformed_camera_name() {
            return Err(Error::InvalidMedia("malformed camera name (tag 2)".into()));
        }
        let primary = Self::primary_offset(metadata)?
            .ok_or_else(|| Error::MissingCapability("missing current source offset".into()))?;
        Self::from_offset(&metadata.camera_identity(), primary)
    }

    // The native renderer also checks the alternative offsets against its
    // measured mounting. Return the source directly to avoid parsing it twice.
    pub(in crate::motion) fn primary_offset(
        metadata: &InsvMetadata,
    ) -> Result<Option<&EmbeddedOffset>> {
        if metadata.has_unsupported_projection()
            || metadata
                .companion
                .as_ref()
                .is_some_and(|other| other.conflicting_offsets)
        {
            return Err(Error::MissingCapability(
                "gyro selection needs unambiguous dual-lens source metadata".into(),
            ));
        }
        // Preserve primary order for V1/V6. Older V3/V2 records also
        // carry the lens identifier and packed version byte.
        for version in [1, 6, 3, 2] {
            if metadata
                .malformed_offsets()
                .any(|key| key == (version, false))
            {
                return Err(Error::MissingCapability(
                    "unresolved current source offset".into(),
                ));
            }
            let mut offsets = metadata
                .offsets
                .iter()
                .filter(|o| !o.original && o.version == version && !o.value.is_empty());
            if let Some(first) = offsets.next() {
                if offsets.any(|other| other.value != first.value) {
                    return Err(Error::MissingCapability(
                        "conflicting current source offsets".into(),
                    ));
                }
                return Ok(Some(first));
            }
        }
        Ok(None)
    }

    pub(crate) fn from_offset(camera: &CameraModel, offset: &EmbeddedOffset) -> Result<Self> {
        let source = if offset.original {
            OffsetSource::Original
        } else {
            OffsetSource::Current
        };
        let calibration = parse_offset(
            &CalibrationCandidate::new(offset.version, None, &offset.value),
            source,
        )?;
        let lens = calibration.lenses[0].lens_type;
        if calibration.lenses[1].lens_type != lens {
            return Err(Error::MissingCapability("mixed source lens pair".into()));
        }
        let version = (calibration.offset_flags >> 8) as u8;
        Self::from_lens(camera, lens, version)
    }

    fn panoramic_axes(version: u8) -> Option<Self> {
        match version {
            0 => Some(Self(147)),
            1 | 4 => Some(Self(145)),
            _ => None,
        }
    }

    /// Resolve an already identified source lens and the version byte in bits
    /// 8 through 15 of its packed offset word. The outer offset generation is separate.
    pub fn from_lens(camera: &CameraModel, lens_id: u32, version: u8) -> Result<Self> {
        let unavailable = || {
            Error::MissingCapability(format!(
                "no gyro axis mapping for {camera:?} lens {lens_id} version {version}"
            ))
        };
        if matches!(camera, CameraModel::Unknown(_)) {
            // Retain the declared identity. A shared lens can still establish
            // the transform when all of its registered mappings agree.
            let mut mappings = lens_profiles_for_id(lens_id)
                .map(|(profile, _)| Self::from_lens(&profile.camera, lens_id, version));
            if let Some(first) = mappings.next() {
                let first = first?;
                for mapping in mappings {
                    if mapping? != first {
                        return Err(Error::MissingCapability(
                            "source lens has conflicting gyro axis mappings".into(),
                        ));
                    }
                }
                return Ok(first);
            }
            return Self::panoramic_axes(version).ok_or_else(unavailable);
        }
        lens_profile(camera, lens_id).ok_or_else(unavailable)?;
        let id = match camera {
            CameraModel::OneRS if lens_id == 62 => 36,
            CameraModel::One | CameraModel::OneR | CameraModel::OneRS | CameraModel::X1 => {
                return Ok(Self::standalone(camera))
            }
            CameraModel::X2 => match version {
                0 => return Ok(Self::standalone(camera)),
                1 | 12 => 26,
                _ => return Err(unavailable()),
            },
            CameraModel::X5 if lens_id == 114 => return Err(unavailable()),
            CameraModel::X3 | CameraModel::X4 if version == 12 => 152,
            CameraModel::X3 | CameraModel::X4 if version == 11 => 145,
            CameraModel::X3
            | CameraModel::X4
            | CameraModel::X4Air
            | CameraModel::X5
            | CameraModel::X6 => return Self::panoramic_axes(version).ok_or_else(unavailable),
            CameraModel::Unknown(_) => return Err(unavailable()),
        };
        Ok(Self(id))
    }

    /// Numeric discriminator returned by GetLensConfig.
    pub fn gyro_type(self) -> u8 {
        self.0
    }

    // A bare normalization request has no lens variant. A file-backed
    // request always resolves the source lens and its version instead.
    pub(in crate::motion) fn standalone(camera: &CameraModel) -> Self {
        match camera {
            CameraModel::One => Self(0),
            CameraModel::OneR | CameraModel::OneRS => Self(17),
            CameraModel::X1 => Self(16),
            CameraModel::X2 => Self(28),
            _ => Self::DEFAULT_RAW,
        }
    }

    pub(in crate::motion) const DEFAULT_RAW: Self = Self(145);

    pub(in crate::motion) fn rotate(self, [x, y, z]: [f64; 3]) -> [f64; 3] {
        match self.0 {
            0 | 17 | 28 => [y, z, x],
            16 | 147 => [y, -z, -x],
            26 => [-y, -z, x],
            36 => [-y, -x, -z],
            145 => [-y, z, -x],
            152 => [x, y, z],
            _ => unreachable!("validated gyro type"),
        }
    }

    /// Apply AlignAxes once to a specific-force vector and angular velocity.
    /// Units are unchanged. No optical or calibrated mounting rotation is applied.
    pub fn align(self, acceleration: [f64; 3], angular_velocity: [f64; 3]) -> Result<StudioAxes> {
        if !acceleration
            .into_iter()
            .chain(angular_velocity)
            .all(f64::is_finite)
        {
            return Err(Error::InvalidMedia("non-finite inertial vector".into()));
        }
        Ok(StudioAxes {
            gravity: self.rotate(acceleration).map(|v| -v),
            angular_velocity: self.rotate(angular_velocity),
        })
    }
}
