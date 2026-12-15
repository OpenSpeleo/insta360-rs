//! Selection is resolved in native MP4 time before projecting exposure timestamps.
use super::{Duration, Error, Result};
use crate::{container::PresentationTrack, FramePairIdentity};
use std::ops::Range;

/// Recording-relative coverage to inspect. A point includes the next presented pair.
/// Trims exclude the end. Ordinals are zero-based within a single chapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MotionSelection {
    Recording,
    Inclusive { start: Duration, end: Duration },
    Trim { start: Duration, end: Duration },
    Frame(FramePairIdentity),
    Ordinals { first: usize, last: usize },
}

impl From<(Duration, Duration)> for MotionSelection {
    fn from((start, end): (Duration, Duration)) -> Self {
        Self::Inclusive { start, end }
    }
}

impl MotionSelection {
    pub(super) fn validate(self, sequence: &crate::RecordingSequence) -> Result<()> {
        match self {
            Self::Inclusive { start, end } if start > end => Err(Error::InvalidMedia(
                "motion interval ends before its start".into(),
            )),
            Self::Trim { start, end } if start >= end => Err(Error::InvalidMedia(
                "motion trim must have positive duration".into(),
            )),
            Self::Frame(id) => id.validate(sequence),
            Self::Ordinals { first, last } if first > last || sequence.chapters.len() != 1 => Err(
                Error::InvalidMedia("invalid single-chapter motion ordinals".into()),
            ),
            _ => Ok(()),
        }
    }

    /// Translate recording time only in a chapter that needs a sample lookup.
    /// An interval containing the next chapter's start necessarily includes its
    /// first pair. A point in the inter-frame gap may also advance to that pair.
    /// All chapters still require complete telemetry in a multi-chapter sequence.
    pub(in crate::media) fn for_chapter(
        self,
        sequence: &crate::RecordingSequence,
        index: usize,
    ) -> Self {
        let origin = sequence.chapters[index].timeline_start;
        let next = sequence
            .chapters
            .get(index + 1)
            .map(|chapter| chapter.timeline_start);
        match self {
            Self::Frame(id) if id.chapter_index != index => Self::Recording,
            Self::Inclusive { start, end } => {
                if start < origin || next.is_some_and(|limit| start == end || end >= limit) {
                    return Self::Recording;
                }
                Self::Inclusive {
                    start: start - origin,
                    end: end.saturating_sub(origin),
                }
            }
            Self::Trim { start, end } => {
                if start < origin || next.is_some_and(|limit| start >= limit || end > limit) {
                    return Self::Recording;
                }
                Self::Trim {
                    start: start - origin,
                    end: end.saturating_sub(origin),
                }
            }
            _ => self,
        }
    }

    pub(super) fn resolve(self, track: &PresentationTrack) -> Result<Range<usize>> {
        let len = track.micros.len();
        let selected = match self {
            Self::Recording => 0..len,
            Self::Inclusive { start, end } => {
                let lo = track.at_or_after(start);
                let hi = if start == end {
                    lo + 1
                } else {
                    track.through(end)
                };
                lo..hi
            }
            Self::Trim { start, end } => track.at_or_after(start)..track.at_or_after(end),
            Self::Frame(id) => {
                let index = track
                    .index_of(id.a_pts, id.a_time_base)
                    .filter(|&index| Some(index) == track.index_of(id.b_pts, id.b_time_base))
                    .ok_or_else(|| {
                        Error::InvalidMedia("pair identity does not match a source frame".into())
                    })?;
                index..index + 1
            }
            Self::Ordinals { first, last } => first..last.saturating_add(1),
        };
        if selected.is_empty() || selected.end > len {
            return Err(Error::InvalidMedia(
                "selected motion interval contains no source frames".into(),
            ));
        }
        Ok(selected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{MotionSupport, MotionUnavailable};
    use crate::{RollingShutterCorrection, Stabilization};

    #[test]
    fn point_trim_and_inclusive_interval_use_native_frame_boundaries() {
        let pts = PresentationTrack::from_ticks(vec![0, 1, 2, 3], 30);
        for (nanos, index) in [
            (33_333_333, 1),
            (33_333_334, 2),
            (66_666_666, 2),
            (66_666_667, 3),
        ] {
            let start = Duration::from_nanos(nanos);
            let point = MotionSelection::Inclusive { start, end: start };
            assert_eq!(point.resolve(&pts).unwrap(), index..index + 1);
        }
        let start = Duration::ZERO;
        let end = Duration::from_millis(100);
        assert_eq!(
            MotionSelection::Trim { start, end }.resolve(&pts).unwrap(),
            0..3
        );
        assert_eq!(
            MotionSelection::Inclusive { start, end }
                .resolve(&pts)
                .unwrap(),
            0..4
        );
        assert_eq!(
            MotionSelection::Trim {
                start,
                end: Duration::from_nanos(66_666_800)
            }
            .resolve(&pts)
            .unwrap(),
            0..3
        );
    }

    #[test]
    fn exact_ordinals_survive_nonzero_origin_and_rounding() {
        let pts = PresentationTrack::from_ticks(vec![2, 1003], 30_000);
        assert_eq!(pts.micros, [67, 33433]);
        assert_eq!(pts.relative_nanos(1), Some(33_366_666));
        assert_ne!(
            PresentationTrack::from_ticks(vec![0, 33366], 1_000_000).relative_nanos(1),
            pts.relative_nanos(1)
        );
        assert!(!pts.same_samples(&PresentationTrack::from_ticks(vec![3, 1004], 30_000)));
        assert_eq!(
            MotionSelection::Ordinals { first: 1, last: 1 }
                .resolve(&pts)
                .unwrap(),
            1..2
        );
        let frame = FramePairIdentity {
            chapter_index: 0,
            a_pts: 1003,
            b_pts: 2006,
            a_time_base: (1, 30_000).into(),
            b_time_base: (1, 60_000).into(),
        };
        assert_eq!(MotionSelection::Frame(frame).resolve(&pts).unwrap(), 1..2);
        for b_pts in [2005, 2007] {
            assert!(MotionSelection::Frame(FramePairIdentity { b_pts, ..frame })
                .resolve(&pts)
                .is_err());
        }
        assert!(MotionSelection::Ordinals {
            first: 1,
            last: usize::MAX
        }
        .resolve(&pts)
        .is_err());
    }

    #[test]
    fn supported_modes_and_readout_are_independent() {
        let support = MotionSupport {
            stabilization_error: None,
            rolling_shutter_error: Some("missing".into()),
            automatic_readout_error: None,
        };
        assert_eq!(
            support.available_modes().collect::<Vec<_>>(),
            [
                Stabilization::Off,
                Stabilization::DirectionLock,
                Stabilization::FlowState
            ]
        );
        for mode in [
            Stabilization::StudioFlowState,
            Stabilization::StudioDirectionLock,
        ] {
            assert_eq!(
                support.check(mode, RollingShutterCorrection::Off),
                Err(MotionUnavailable::Algorithm)
            );
        }
        assert!(support
            .check(Stabilization::FlowState, RollingShutterCorrection::Auto)
            .is_ok());
        assert_eq!(
            support.check(
                Stabilization::DirectionLock,
                RollingShutterCorrection::Required
            ),
            Err(MotionUnavailable::Readout)
        );
        assert_eq!(
            support.check(Stabilization::Off, RollingShutterCorrection::Required),
            Err(MotionUnavailable::Disabled)
        );
    }
}
