//! Image evidence for unresolved automatic optics. Compare the measured
//! per-unit projections in the overlap, never infer intrinsics from pixels.
use super::{render::check_cancel, DecodedVideoFrame, RgbFrameConverter};
use crate::{
    calibration::OffsetSource,
    container::{GuardDetectedType, InsvMetadata, LensAccessoryType, OffsetState},
    optics::{merge_selection, OpticalEvidence, OpticalProfile},
    paired::PairedReader,
    stitch::{calibration_to_source_dimensions, project_camera_ray},
    CalibrationResolver, Error, LensFrame, OpticalSelection, RecordingChapter, RecordingSequence,
    ResolvedCalibration, Result, StitchConfig,
};
use std::{sync::atomic::AtomicBool, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImageSearch {
    Guard,
    Housing,
}

// Candidate evaluation uses explicit selections. Avoid overriding a concrete
// or malformed declaration on either lens during automatic image analysis.
fn image_search(metadata: &InsvMetadata) -> Option<ImageSearch> {
    if metadata.ambiguous_metadata
        || metadata.malformed_optical_tag().is_some()
        || metadata.has_hdr_declaration()
    {
        return None;
    }
    let primary = (
        metadata.offset_state,
        metadata.guard_detected_type,
        metadata.lens_accessory_type,
    );
    let secondary = metadata.companion.as_ref().map(|other| {
        (
            other.offset_state,
            other.guard_detected_type,
            other.lens_accessory_type,
        )
    });
    let mut search = None;
    for (state, guard, accessory) in std::iter::once(primary).chain(secondary) {
        if !matches!(guard, None | Some(GuardDetectedType::Unknown))
            || !matches!(state, None | Some(OffsetState::Automatic))
        {
            return None;
        }
        let class = match accessory {
            Some(LensAccessoryType::DivingHousing) => ImageSearch::Housing,
            None | Some(LensAccessoryType::Unknown | LensAccessoryType::Standard) => {
                if state.is_none() {
                    continue;
                }
                ImageSearch::Guard
            }
            _ => return None,
        };
        if search.is_some_and(|previous| previous != class) {
            return None;
        }
        search = Some(class);
    }
    search
}

/// Resolves recorded or explicit optics first. Inconclusive automatic guard
/// or housing declarations may use bounded image analysis. A probe never
/// triggers decoding and image evidence never changes the recording.
pub fn resolve_chapter_calibration(
    chapter: &RecordingChapter,
    config: &StitchConfig,
    cancel: &AtomicBool,
) -> Result<ResolvedCalibration> {
    check_cancel(cancel)?;
    let metadata = &chapter.inspection.metadata;
    let resolver = CalibrationResolver::new(config.calibration_policy);
    let requested = config.optical_selection();
    let result = resolver.resolve_metadata(metadata, &requested, OffsetSource::Current);
    if !matches!(result, Err(Error::MissingCalibration(_))) {
        return result;
    }
    let Some(search) = image_search(metadata) else {
        return result;
    };
    let detected = classify(chapter, &resolver, search, cancel)?;
    let effective = merge_selection(requested, detected)?;
    let mut calibration = resolver.resolve_metadata(metadata, &effective, OffsetSource::Current)?;
    if let Some(resolution) = &mut calibration.optical_resolution {
        resolution.detected = detected;
        resolution.requested = requested;
        resolution.evidence = OpticalEvidence::ImageAlignment;
        // This comparison only distinguishes bare and guarded lenses. For
        // X4, 108 is an average fallback, not evidence for either 106 or 107.
        if detected.lens_accessory == crate::LensAccessory::ProtectorAS {
            resolution.guard_material_unknown = true;
            resolution.detected.lens_accessory = crate::LensAccessory::Auto;
        }
    }
    Ok(calibration)
}

fn inconclusive() -> Error {
    Error::MissingCalibration("No reliable accessory match in the lens overlap. Select the housing, environment and lens accessory.".into())
}

// Measure only distinct calibrated paths. A shared guard curve cannot tell
// glass from plastic or establish an ND strength.
fn classify(
    chapter: &RecordingChapter,
    resolver: &CalibrationResolver,
    search: ImageSearch,
    cancel: &AtomicBool,
) -> Result<OpticalSelection> {
    use OpticalProfile::*;
    let metadata = &chapter.inspection.metadata;
    let mut candidates = Vec::new();
    // The imaging evidence is local to the declared accessory class.
    // A nearby object can mimic a housing's refractive displacement.
    let profiles: &[OpticalProfile] = if search == ImageSearch::Housing {
        &[
            InvisibleDiveCaseAir,
            InvisibleDiveCaseUnderwater,
            DiveCaseProAir,
            DiveCaseProUnderwater,
        ]
    } else {
        &[BareAir, ProtectorAS]
    };
    for &profile in profiles {
        let selection = profile.selection();
        if let Ok(calibration) =
            resolver.resolve_metadata(metadata, &selection, OffsetSource::Current)
        {
            if calibration.validate_for_stitching().is_ok() {
                candidates.push((selection, calibration));
            }
        }
    }
    if candidates.len() < 2 {
        return Err(inconclusive());
    }
    let mut source = chapter.clone();
    source.timeline_start = Duration::ZERO;
    let sequence = RecordingSequence {
        chapters: vec![source],
        duration: chapter.duration,
        complete: true,
        warnings: vec![],
    };
    let mut converter = RgbFrameConverter::default();
    let mut observations = Vec::new();
    let mut last_pair = None;
    let mut decode_error = None;
    for numerator in [1, 2, 3, 4] {
        check_cancel(cancel)?;
        let start = (chapter.duration / 5) * numerator;
        let mut decoder = PairedReader::open(&sequence, start)?;
        let pair = match decoder.next_pair(cancel) {
            Ok(Some(pair)) => pair,
            Ok(None) => continue,
            Err(error @ Error::Media(_)) => {
                decode_error = Some(error);
                continue;
            }
            Err(error) => return Err(error),
        };
        if last_pair == Some(pair.timestamp_micros) {
            continue;
        }
        last_pair = Some(pair.timestamp_micros);
        let mut sample = |frame: &ffmpeg_next::frame::Video| {
            let width = frame.width().min(768);
            let height = frame.height().min(768);
            converter.convert_scaled(&DecodedVideoFrame::borrow(frame), width, height)
        };
        let frames = [sample(&pair.a)?, sample(&pair.b)?];
        drop(pair);
        drop(decoder);
        observations.push(
            candidates
                .iter()
                .map(|(_, c)| {
                    check_cancel(cancel)?;
                    measure(&frames, c)
                })
                .collect::<Result<Vec<_>>>()?,
        );
    }
    let winner =
        consensus(&observations).ok_or_else(|| decode_error.unwrap_or_else(inconclusive))?;
    Ok(candidates[winner].0)
}

// Sample the same spherical patch from each eye at quarter-degree spacing.
// Compare local structure rather than absolute intensity, which varies with
// automatic exposure. Exclude textureless sectors and unsupported rays.
const SECTORS: usize = 36;
type Scores = [Option<f64>; SECTORS];

fn measure(frames: &[LensFrame; 2], calibration: &ResolvedCalibration) -> Result<Scores> {
    let geometry = [
        calibration.geometry_for_lens(0)?,
        calibration.geometry_for_lens(1)?,
    ];
    let rotation = calibration.lenses[0].orientation.inverse();
    let mut scores = [None; SECTORS];
    for (sector, score) in scores.iter_mut().enumerate() {
        let mut stats = Correlation::default();
        for i in -12..=12 {
            let (sin, cos) = ((sector as f64 * 10. + f64::from(i) * 0.25).to_radians()).sin_cos();
            for j in -8..=8 {
                let (z, r) = (f64::from(j) * 0.25).to_radians().sin_cos();
                let ray = rotation.rotate_vector([cos * r, sin * r, z]);
                let sample = |index: usize| {
                    let lens = &calibration.lenses[index];
                    let frame = &frames[index];
                    let (x, y) = project_camera_ray(
                        lens,
                        lens.orientation.rotate_vector(ray),
                        Some(geometry[index]),
                    )?;
                    let (x, y) = calibration_to_source_dimensions(
                        (frame.width(), frame.height()),
                        lens,
                        index,
                        x,
                        y,
                    );
                    luminance(frame, x, y)
                };
                if let (Some(a), Some(b)) = (sample(0), sample(1)) {
                    stats.add(a, b);
                }
            }
        }
        *score = stats.score();
    }
    Ok(scores)
}

fn luminance(frame: &LensFrame, x: f64, y: f64) -> Option<f64> {
    if !(0.0..f64::from(frame.width() - 1)).contains(&x)
        || !(0.0..f64::from(frame.height() - 1)).contains(&y)
    {
        return None;
    }
    let stride = frame.width() as usize;
    let offset = y as usize * stride + x as usize;
    let value = |i: usize| {
        let rgb = &frame.as_rgb8()[i * 3..];
        f64::from(rgb[0]) * 0.2126 + f64::from(rgb[1]) * 0.7152 + f64::from(rgb[2]) * 0.0722
    };
    let row = |i| value(i) * (1.0 - x.fract()) + value(i + 1) * x.fract();
    Some(row(offset) * (1.0 - y.fract()) + row(offset + stride) * y.fract())
}

#[derive(Default)]
struct Correlation {
    n: f64,
    a: f64,
    b: f64,
    aa: f64,
    bb: f64,
    ab: f64,
}
impl Correlation {
    fn add(&mut self, a: f64, b: f64) {
        self.n += 1.;
        self.a += a;
        self.b += b;
        self.aa += a * a;
        self.bb += b * b;
        self.ab += a * b;
    }
    fn score(&self) -> Option<f64> {
        let va = self.n * self.aa - self.a * self.a;
        let vb = self.n * self.bb - self.b * self.b;
        if self.n < 200. || va.min(vb) < (4. * self.n).powi(2) {
            return None;
        }
        Some((self.n * self.ab - self.a * self.b) / (va * vb).sqrt())
    }
}

fn consensus(observations: &[Vec<Scores>]) -> Option<usize> {
    let mut votes = vec![0usize; observations.first()?.len()];
    let mut supported = vec![0usize; votes.len()];
    for scores in observations {
        let before = votes.clone();
        for sector in 0..SECTORS {
            let mut ranked: Vec<_> = scores
                .iter()
                .enumerate()
                .filter_map(|(i, s)| s[sector].map(|v| (i, v)))
                .collect();
            ranked.sort_unstable_by(|a, b| b.1.total_cmp(&a.1));
            if let [(index, best), (_, second), ..] = ranked.as_slice() {
                if *best >= 0.6 && best - second >= 0.05 {
                    votes[*index] += 1;
                }
            }
        }
        for (i, &count) in votes.iter().enumerate() {
            supported[i] += usize::from(count > before[i]);
        }
    }
    // A qualified match needs a strict majority over all samples, with
    // at least eight decisive patches across two independent frame pairs.
    let total = votes.iter().sum::<usize>();
    votes
        .iter()
        .enumerate()
        .position(|(i, v)| supported[i] >= 2 && *v >= 8 && v * 2 > total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_analysis_requires_decodable_optical_declarations() {
        let needs_pixels = |wire: &[u8]| {
            image_search(&crate::container::decode_metadata_record(wire).unwrap()).is_some()
        };
        // Automatic state, with no guard result or an explicitly unknown result.
        assert!(needs_pixels(&[0xa0, 4, 6]));
        assert!(needs_pixels(&[0xa0, 4, 6, 0xc0, 6, 0]));
        assert!(needs_pixels(&[0xd0, 11, 21])); // housing without a state
        for wire in [
            &[0xa0, 4, 6, 0xd2, 11, 1, 17][..], // wrong-wire lens accessory
            &[0xd0, 11, 21, 0xa2, 4, 1, 10],    // wrong-wire offset state
            &[0xa0, 4, 6, 0xc2, 6, 1, 1],       // wrong-wire guard result
        ] {
            assert!(!needs_pixels(wire), "{wire:?}");
        }
    }

    #[test]
    fn low_contrast_or_tied_overlap_never_selects_optics() {
        let mut stats = Correlation::default();
        for i in 0..400 {
            stats.add(20. + f64::from(i % 2), 10.);
        }
        assert_eq!(stats.score(), None);
        assert_eq!(
            consensus(&[vec![[Some(0.95); SECTORS], [Some(0.94); SECTORS]]]),
            None
        );
    }

    #[test]
    fn one_frame_cannot_outvote_an_inconclusive_clip() {
        let clear = vec![[Some(0.92); SECTORS], [Some(0.48); SECTORS]];
        assert_eq!(consensus(std::slice::from_ref(&clear)), None);
        assert_eq!(consensus(&[clear.clone(), clear]), Some(0));
    }
}
