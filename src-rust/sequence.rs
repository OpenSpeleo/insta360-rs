//! Verified camera chapters, kept separate from simultaneous lens-file pairs.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::container::{
    CompanionMetadata, FileSplitType, InsvInspection, PanoRecordType, RecordingGroup, StreamType,
};
use crate::error::io_error;
use crate::{Error, InputSet, Result};

const MAX_CHAPTERS: usize = 4096;

/// One temporal chapter and its simultaneous lens inputs.
#[derive(Clone, Debug)]
pub struct RecordingChapter {
    pub inputs: InputSet,
    pub inspection: InsvInspection,
    /// Declared audio tracks across all simultaneous input files.
    pub audio_track_count: usize,
    pub timeline_start: Duration,
    pub duration: Duration,
    pub group_index: Option<u32>,
}

/// Camera-associated original chapters; group submedia metadata does not prove coverage.
#[derive(Clone, Debug)]
pub struct RecordingSequence {
    pub chapters: Vec<RecordingChapter>,
    pub duration: Duration,
    /// Coverage of the selected scope is verified. Split-group submedia metadata
    /// cannot establish this; nonsplit and explicit single selections can.
    pub complete: bool,
    pub warnings: Vec<String>,
}

impl RecordingSequence {
    /// Opens precisely one chapter, even when other recording parts are missing.
    pub fn single(inputs: InputSet) -> Result<Self> {
        Ok(Self::one_chapter(inspect_chapter(inputs)?))
    }

    fn one_chapter(chapter: RecordingChapter) -> Self {
        Self {
            duration: chapter.duration,
            chapters: vec![chapter],
            complete: true,
            warnings: Vec::new(),
        }
    }

    /// Validates and orders explicitly provided camera chapters by raw group index.
    /// Arbitrary concatenation is intentionally not supported.
    pub fn new(inputs: Vec<InputSet>) -> Result<Self> {
        if inputs.is_empty() || inputs.len() > MAX_CHAPTERS {
            return Err(invalid("a recording requires between 1 and 4096 chapters"));
        }
        let chapters = inputs
            .into_iter()
            .map(inspect_chapter)
            .collect::<Result<Vec<_>>>()?;
        Self::from_chapters(chapters)
    }

    /// Finds temporal siblings only when the selected file explicitly declares splitting.
    /// Invalid/unrelated neighbors never change the selected file's association.
    pub fn discover(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let inputs = InputSet::discover(path)?;
        Self::discover_selected(vec![(path.to_owned(), inputs)])?
            .pop()
            .map(|(_, recording)| recording)
            .ok_or_else(|| invalid("missing selected recording"))
    }

    /// Opens a picker selection in first-selected order. Each result retains
    /// its original canonical selection path, even a rear lens or later chapter.
    /// Only explicit selection can establish a renamed pair. When discovery is
    /// disabled, each selected chapter is returned as its own complete scope.
    pub fn from_selection(paths: &[PathBuf], discover: bool) -> Result<Vec<(PathBuf, Self)>> {
        if paths.is_empty() || paths.len() > MAX_CHAPTERS * 2 {
            return Err(invalid("select between 1 and 8192 INSV files"));
        }
        let paths = paths
            .iter()
            .map(|path| canonical(path))
            .collect::<Result<Vec<_>>>()?;
        let mut pairs = BTreeMap::new();
        if paths.len() > 1 {
            for pair in InputSet::selected_pairs(&paths)? {
                for path in pair.paths() {
                    pairs.insert(path.clone(), pair.clone());
                }
            }
        }
        let mut selected = Vec::new();
        let mut claimed = BTreeSet::new();
        for path in paths {
            if claimed.contains(&path) {
                continue;
            }
            let inputs = match pairs.remove(&path) {
                Some(pair) => pair,
                None => InputSet::discover(&path)?,
            };
            for member in canonical_paths(&inputs)? {
                if !claimed.insert(member) {
                    return Err(invalid("ambiguous simultaneous lens selection"));
                }
            }
            selected.push((path, inputs));
        }
        if discover {
            Self::discover_selected(selected)
        } else {
            selected
                .into_iter()
                .map(|(path, inputs)| Ok((path, Self::single(inputs)?)))
                .collect()
        }
    }

    fn discover_selected(selected: Vec<(PathBuf, InputSet)>) -> Result<Vec<(PathBuf, Self)>> {
        let mut recordings = Vec::<(PathBuf, Vec<RecordingChapter>)>::new();
        let mut groups = BTreeMap::new();
        let mut directories = BTreeMap::<PathBuf, BTreeSet<usize>>::new();
        let mut claimed = BTreeSet::new();
        // Claim both eyes of every selected chapter before any directory scan.
        for (path, inputs) in selected {
            let members = canonical_paths(&inputs)?;
            let chapter = inspect_chapter(inputs)?;
            validate_selection(&chapter)?;
            let index = if chapter.inspection.metadata.file_split_type == Some(FileSplitType::Split)
            {
                let group = chapter_group(&chapter)?;
                let key = (group.identity.clone(), group.capture_type);
                let index = *groups.entry(key).or_insert(recordings.len());
                for member in chapter.inputs.paths() {
                    let directory = member
                        .parent()
                        .filter(|parent| !parent.as_os_str().is_empty())
                        .unwrap_or_else(|| Path::new("."));
                    directories
                        .entry(directory.to_owned())
                        .or_default()
                        .insert(index);
                }
                index
            } else {
                recordings.len()
            };
            claimed.extend(members);
            if index == recordings.len() {
                recordings.push((path, vec![chapter]));
            } else {
                recordings[index].1.push(chapter);
            }
        }
        for (directory, eligible) in directories {
            discover_neighbors(&directory, &mut claimed, |chapter| {
                let Ok(group) = chapter_group(&chapter) else {
                    return;
                };
                let key = (group.identity.clone(), group.capture_type);
                if let Some(&index) = groups.get(&key).filter(|&index| eligible.contains(index)) {
                    recordings[index].1.push(chapter);
                }
            })?;
        }
        recordings
            .into_iter()
            .map(|(anchor, chapters)| Ok((anchor, Self::from_chapters(chapters)?)))
            .collect()
    }

    /// Returns original paths in chapter order, primary lens first.
    pub fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.chapters
            .iter()
            .flat_map(|chapter| chapter.inputs.paths())
    }

    /// Reports a substantial uncovered interval on the camera's capture clock.
    ///
    /// This is positive evidence of discontinuous footage, not a completeness
    /// test. Raw-gyro timestamps use microseconds. A one-second allowance avoids
    /// treating encoder priming, frame rounding and small boundary overlaps as
    /// absent footage. Unknown clocks and time-lapse captures remain unverified;
    /// filename counters and submedia index gaps are never consulted.
    pub fn has_capture_gap(&self) -> bool {
        self.chapters.windows(2).any(|chapters| {
            let first = &chapters[0];
            let next = &chapters[1];
            let (Some(start), Some(next_start)) = (
                capture_start(&first.inspection),
                capture_start(&next.inspection),
            ) else {
                return false;
            };
            start
                .checked_add(first.duration)
                .and_then(|end| end.checked_add(Duration::from_secs(1)))
                .is_some_and(|end| next_start > end)
        })
    }

    /// Whether an associated preview represents footage absent from these originals.
    ///
    /// Preview files are optional. When one exists, its camera, identity, split
    /// declaration and capture clock must agree before it can provide evidence.
    /// Comparing actual capture intervals avoids assumptions about preview index
    /// stride, original filenames, or how many previews a camera produces.
    pub fn lacks_preview_footage(&self, preview: &InsvInspection) -> bool {
        let Some(first) = self.chapters.first() else {
            return false;
        };
        let (Some(group), Some(preview_group)) = (
            first.inspection.metadata.recording_group.as_ref(),
            preview.metadata.recording_group.as_ref(),
        ) else {
            return false;
        };
        if preview.metadata.file_split_type != Some(FileSplitType::Split)
            || preview.metadata.sequence_metadata_invalid
            || first.inspection.metadata.file_split_type != Some(FileSplitType::Split)
            || group.identity.is_empty()
            || group.identity != preview_group.identity
            || group.capture_type != preview_group.capture_type
            || first.inspection.metadata.serial.is_none()
            || first.inspection.metadata.serial != preview.metadata.serial
            || first.inspection.metadata.camera_name != preview.metadata.camera_name
        {
            return false;
        }
        let Some(preview_start) = capture_start(preview) else {
            return false;
        };
        let Some(preview_end) = preview
            .duration
            .filter(|duration| !duration.is_zero())
            .and_then(|duration| preview_start.checked_add(duration))
        else {
            return false;
        };
        // An unknown original clock cannot establish an uncovered interval.
        let starts: Option<Vec<_>> = self
            .chapters
            .iter()
            .map(|chapter| capture_start(&chapter.inspection))
            .collect();
        let Some(starts) = starts else {
            return false;
        };
        let allowance = Duration::from_secs(1);
        let mut covered_until = preview_start;
        for (chapter, start) in self.chapters.iter().zip(starts) {
            let Some(end) = start.checked_add(chapter.duration) else {
                return false;
            };
            if end < covered_until.saturating_sub(allowance) {
                continue;
            }
            if start > covered_until.saturating_add(allowance) {
                return true;
            }
            covered_until = covered_until.max(end);
            if preview_end <= covered_until.saturating_add(allowance) {
                return false;
            }
        }
        true
    }

    /// Resolves a half-open recording time to its chapter index.
    pub fn chapter_at(&self, time: Duration) -> Option<usize> {
        self.chapters.iter().position(|chapter| {
            time >= chapter.timeline_start && time < chapter.timeline_start + chapter.duration
        })
    }

    /// Rejects unresolved coverage before promising the entire recording.
    ///
    /// Split-group indices and totals enumerate submedia, including previews;
    /// they cannot establish how many original video chapters should exist.
    /// Export operations process validated available chapters without this guard.
    pub fn require_complete(&self) -> Result<()> {
        if self.complete {
            Ok(())
        } else {
            Err(invalid(
                "recording completeness is unknown; group metadata cannot verify that all original recording parts are available",
            ))
        }
    }

    fn from_chapters(mut chapters: Vec<RecordingChapter>) -> Result<Self> {
        if chapters.is_empty() || chapters.len() > MAX_CHAPTERS {
            return Err(invalid("invalid recording chapter count"));
        }
        for chapter in &chapters {
            validate_selection(chapter)?;
        }
        if chapters.len() == 1
            && chapters[0].inspection.metadata.file_split_type != Some(FileSplitType::Split)
        {
            return Ok(Self::one_chapter(chapters.remove(0)));
        }
        let identity = chapter_group(&chapters[0])?.clone();
        let mut known_total = (identity.total != 0).then_some(identity.total);
        let first_inspection = &chapters[0].inspection;
        for chapter in &chapters {
            let group = chapter_group(chapter)?;
            if group.identity != identity.identity || group.capture_type != identity.capture_type {
                return Err(invalid(
                    "chapters do not share a camera recording identity and capture type",
                ));
            }
            if group.total != 0 {
                if known_total.is_some_and(|total| total != group.total) {
                    return Err(invalid("chapters declare conflicting recording totals"));
                }
                known_total = Some(group.total);
            }
            validate_compatibility(first_inspection, &chapter.inspection)?;
        }
        chapters.sort_by_key(|chapter| chapter.group_index);
        for pair in chapters.windows(2) {
            if pair[0].group_index == pair[1].group_index {
                return Err(invalid("duplicate recording chapter index"));
            }
        }
        let mut duration = Duration::ZERO;
        for chapter in &mut chapters {
            chapter.timeline_start = duration;
            duration = duration
                .checked_add(chapter.duration)
                .ok_or_else(|| invalid("recording duration overflow"))?;
        }
        Ok(Self {
            chapters,
            duration,
            complete: false,
            warnings: Vec::new(),
        })
    }
}

fn capture_start(inspection: &InsvInspection) -> Option<Duration> {
    let metadata = &inspection.metadata;
    if metadata.is_raw_gyro != Some(true) || !inspection.supports_realtime_clock() {
        return None;
    }
    let timestamp = u64::try_from(metadata.first_frame_timestamp?).ok()?;
    Some(Duration::from_micros(timestamp))
}

fn chapter_group(chapter: &RecordingChapter) -> Result<&RecordingGroup> {
    let metadata = &chapter.inspection.metadata;
    if metadata.sequence_metadata_invalid || metadata.file_split_type != Some(FileSplitType::Split)
    {
        return Err(invalid(
            "temporal grouping requires an unambiguous split-recording declaration",
        ));
    }
    metadata
        .recording_group
        .as_ref()
        .filter(|group| !group.identity.is_empty())
        .ok_or_else(|| invalid("split recording is missing its group identity"))
}

fn discover_neighbors(
    directory: &Path,
    claimed: &mut BTreeSet<PathBuf>,
    mut accept: impl FnMut(RecordingChapter),
) -> Result<()> {
    let entries = fs::read_dir(directory).map_err(|error| io_error(directory, error))?;
    let mut inspected = 0;
    for entry in entries {
        let candidate = entry.map_err(|error| io_error(directory, error))?.path();
        if !candidate
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("insv"))
            || !candidate.is_file()
        {
            continue;
        }
        inspected += 1;
        if inspected > MAX_CHAPTERS * 2 {
            return Err(invalid(
                "directory contains too many INSV candidates; select chapters explicitly",
            ));
        }
        if claimed.contains(&candidate) {
            continue;
        }
        let Ok(inputs) = InputSet::discover(&candidate) else {
            continue;
        };
        let members = canonical_paths(&inputs)?;
        if members.iter().any(|path| claimed.contains(path)) {
            continue;
        }
        claimed.extend(members);
        if let Ok(chapter) = inspect_chapter(inputs) {
            if validate_selection(&chapter).is_ok() {
                accept(chapter);
            }
        }
    }
    Ok(())
}

fn validate_selection(chapter: &RecordingChapter) -> Result<()> {
    let inspection = &chapter.inspection;
    if chapter.inputs.paths().len() == 1
        && (inspection.metadata.pano_record_type == Some(PanoRecordType::SplitFile)
            || inspection.metadata.stream_type == Some(StreamType::DualStreamFiles))
    {
        return Err(invalid(
            "a split-file panorama requires both original lens files",
        ));
    }
    inspection.metadata.validate_lens_streams()?;
    if inspection.metadata.sequence_metadata_invalid || inspection.metadata.ambiguous_metadata {
        Err(invalid(
            "recording has malformed or conflicting sequence metadata; select a single chapter explicitly",
        ))
    } else {
        Ok(())
    }
}

fn canonical(path: &Path) -> Result<PathBuf> {
    fs::canonicalize(path).map_err(|error| io_error(path, error))
}

fn canonical_paths(inputs: &InputSet) -> Result<Vec<PathBuf>> {
    inputs.paths().iter().map(|path| canonical(path)).collect()
}

pub(crate) fn validate_companion(
    inspection: &InsvInspection,
    secondary: &InsvInspection,
) -> Result<CompanionMetadata> {
    if inspection.metadata.sequence_metadata_invalid
        || secondary.metadata.sequence_metadata_invalid
        || inspection.metadata.ambiguous_metadata
        || secondary.metadata.ambiguous_metadata
        || inspection.metadata.recording_group != secondary.metadata.recording_group
        || inspection.metadata.file_split_type != secondary.metadata.file_split_type
        || inspection.metadata.serial != secondary.metadata.serial
        || inspection.metadata.camera_name != secondary.metadata.camera_name
    {
        return Err(invalid(
            "simultaneous lens files disagree about recording identity",
        ));
    }
    if inspection.duration != secondary.duration
        || inspection.fps != secondary.fps
        || !inspection
            .video_tracks
            .iter()
            .map(|track| (track.width, track.height))
            .eq(secondary
                .video_tracks
                .iter()
                .map(|track| (track.width, track.height)))
        || inspection.metadata.crop_window != secondary.metadata.crop_window
        || inspection.metadata.file_rotation != secondary.metadata.file_rotation
        || inspection.metadata.stream_type != secondary.metadata.stream_type
        || inspection.metadata.pano_record_type != secondary.metadata.pano_record_type
        || inspection.metadata.gamma_mode != secondary.metadata.gamma_mode
    {
        return Err(invalid(
            "simultaneous lens files disagree about video timing, geometry, or color",
        ));
    }
    let a = &inspection.metadata;
    let b = &secondary.metadata;
    let mut companion = CompanionMetadata::from(secondary);
    companion.conflicting_streams = a
        .first_frame_timestamp
        .zip(b.first_frame_timestamp)
        .is_some_and(|(first, second)| match (a.is_raw_gyro, b.is_raw_gyro) {
            (Some(true), Some(false)) => i128::from(first) != i128::from(second) * 1000,
            (Some(false), Some(true)) => i128::from(first) * 1000 != i128::from(second),
            _ => first != second,
        })
        || a.codec_type
            .zip(b.codec_type)
            .is_some_and(|(first, second)| first != second)
        || inspection
            .video_tracks
            .iter()
            .zip(&secondary.video_tracks)
            .any(|(first, second)| first.codec != second.codec);
    // Field 145 preserves opaque descriptors, including per-lens data. Only
    // the actual factory offsets participate in calibrated projection.
    companion.conflicting_offsets = !b.offsets.is_empty() && a.offsets != b.offsets;
    Ok(companion)
}

fn inspect_chapter(mut inputs: InputSet) -> Result<RecordingChapter> {
    let mut inspections = inputs.inspect()?;
    let audio_track_count = inspections.iter().map(|item| item.audio_track_count).sum();
    let inspection = inspections.remove(0);
    let duration = inspection
        .duration
        .filter(|duration| !duration.is_zero())
        .ok_or_else(|| invalid("recording chapter has no positive video duration"))?;
    let group_index = inspection
        .metadata
        .recording_group
        .as_ref()
        .map(|group| group.index);
    Ok(RecordingChapter {
        inputs,
        inspection,
        audio_track_count,
        timeline_start: Duration::ZERO,
        duration,
        group_index,
    })
}

fn validate_compatibility(first: &InsvInspection, next: &InsvInspection) -> Result<()> {
    if first.metadata.serial.is_none()
        || first.metadata.serial != next.metadata.serial
        || first.metadata.camera_name != next.metadata.camera_name
        || first.video_tracks != next.video_tracks
        || first.fps != next.fps
        || first.metadata.reverse_video_track_order != next.metadata.reverse_video_track_order
        || first.metadata.crop_window != next.metadata.crop_window
        || first.metadata.gamma_mode != next.metadata.gamma_mode
        || first.metadata.capture_color_mode() != next.metadata.capture_color_mode()
    {
        return Err(invalid(
            "recording chapters have incompatible camera, video, timing, or color properties",
        ));
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> Error {
    Error::InvalidMedia(message.into())
}
