//! Lossless encoded-stream and metadata extraction without decoding or stitching.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{BufWriter, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use self::artifacts::InputArtifacts;
use crate::error::io_error;
use crate::{Error, InputSet, RecordingSequence, Result};

mod archive;
mod artifacts;
mod container;
mod metadata;
mod streams;

/// Current work in a lossless extraction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExtractionPhase {
    /// Preserving container structures and proprietary metadata.
    Container,
    /// Archiving encoded packets and writing compatible playable copies.
    Streams,
    /// Finalizing the manifest and publishing the complete directory.
    Finalizing,
}

/// Byte-based progress; output size is an estimate because metadata is duplicated.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractionProgress {
    /// Current extraction stage.
    pub phase: ExtractionPhase,
    /// Zero-based file position across all recording chapters.
    pub input_index: usize,
    /// Total source files, including simultaneous lens files.
    pub input_count: usize,
    /// Original bytes copied to artifacts, including compatible playable copies.
    pub bytes_copied: u64,
    /// Estimated copied bytes; generated JSON is not included in byte counters.
    pub total_bytes_estimate: u64,
    /// Monotonic wall time since the operation started.
    pub elapsed_ms: u64,
    /// True only after the complete destination has been published.
    pub completed: bool,
}

pub(super) struct ProgressTracker<'a> {
    cancel: &'a AtomicBool,
    callback: &'a mut dyn FnMut(ExtractionProgress),
    progress: ExtractionProgress,
    started: Instant,
    last_emitted: Instant,
}

impl<'a> ProgressTracker<'a> {
    fn new(
        cancel: &'a AtomicBool,
        callback: &'a mut dyn FnMut(ExtractionProgress),
        input_count: usize,
        bytes: u64,
    ) -> Self {
        let now = Instant::now();
        Self {
            cancel,
            callback,
            progress: ExtractionProgress {
                phase: ExtractionPhase::Container,
                input_index: 0,
                input_count,
                bytes_copied: 0,
                total_bytes_estimate: bytes.saturating_mul(2),
                elapsed_ms: 0,
                completed: false,
            },
            started: now,
            last_emitted: now,
        }
    }

    pub(super) fn check(&self) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }

    pub(super) fn copied(&mut self, bytes: usize) -> Result<()> {
        self.check()?;
        self.progress.bytes_copied = self
            .progress
            .bytes_copied
            .checked_add(bytes as u64)
            .ok_or_else(|| Error::InvalidMedia("extraction byte count overflow".into()))?;
        self.emit(false);
        Ok(())
    }

    fn phase(&mut self, phase: ExtractionPhase, input_index: usize) -> Result<()> {
        self.check()?;
        self.progress.phase = phase;
        self.progress.input_index = input_index;
        self.emit(true);
        self.check()
    }

    fn emit(&mut self, force: bool) {
        if force || self.last_emitted.elapsed() >= Duration::from_millis(100) {
            self.progress.elapsed_ms =
                self.started.elapsed().as_millis().min(u64::MAX as u128) as u64;
            (self.callback)(self.progress.clone());
            self.last_emitted = Instant::now();
        }
    }
}

/// Completed extraction. Files are published only after the entire operation succeeds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractionReport {
    /// Absolute path to the completed output directory.
    pub output_dir: PathBuf,
    /// Absolute path to the JSON manifest describing all inputs and artifacts.
    pub manifest_path: PathBuf,
    /// Number of original files processed, including explicitly paired lenses.
    pub input_count: usize,
    /// Number of demuxed streams, including audio and data streams.
    pub stream_count: usize,
    /// Number of individually extracted ExtraInfo records.
    pub record_count: usize,
    /// Absolute paths to all generated files, including the manifest.
    pub files: Vec<PathBuf>,
    /// Unsupported interpretations or playable copies; raw artifacts remain available.
    pub warnings: Vec<String>,
}

pub(super) struct ComponentExtraction {
    pub description: Value,
    pub files: Vec<PathBuf>,
    pub warnings: Vec<String>,
    pub item_count: usize,
}

/// Extracts every encoded stream and available metadata into a target folder.
///
/// Video and audio are copied without decoding, stitching, or changing their
/// bit depth. Every stream also has raw packets and a timing index, including
/// streams that cannot be remuxed into a playable file. Container metadata and
/// ExtraInfo records are preserved independently of their typed interpretation.
///
/// The target must be absent or an empty, non-symlink directory. Work is staged
/// in an owned sibling directory; failure removes only that staging directory.
/// Each input gets its own `input-00`, `input-01` directory. Paths within the
/// manifest's component descriptions are relative to that input directory.
/// This synchronous operation requires the `media` feature and no encoder,
/// camera model, calibration, stabilization, or GPU configuration.
pub fn extract(inputs: &InputSet, output_dir: impl AsRef<Path>) -> Result<ExtractionReport> {
    extract_controlled(inputs, output_dir, &AtomicBool::new(false), |_| {})
}

/// Extracts original components with cooperative cancellation and byte progress.
/// Cancellation and errors discard only the job-owned staging directory.
pub fn extract_controlled(
    inputs: &InputSet,
    output_dir: impl AsRef<Path>,
    cancelled: &AtomicBool,
    mut progress: impl FnMut(ExtractionProgress),
) -> Result<ExtractionReport> {
    extract_impl(
        &[(inputs, Duration::ZERO)],
        None,
        output_dir.as_ref(),
        cancelled,
        &mut progress,
    )
}

/// Unpacks every chapter and makes continuous compatible camera/audio copies.
/// Recording-wide metadata and timed telemetry accompany the continuous copies.
/// Original packets, timestamp indexes and metadata share indexed category bundles
/// under `metadata/`; no per-part directories are published.
/// Processes available original chapters without claiming whole-recording coverage.
pub fn extract_sequence(
    sequence: &RecordingSequence,
    output_dir: impl AsRef<Path>,
    cancelled: &AtomicBool,
    mut progress: impl FnMut(ExtractionProgress),
) -> Result<ExtractionReport> {
    if sequence.chapters.is_empty() {
        return Err(Error::InvalidMedia("recording sequence is empty".into()));
    }
    let inputs = sequence
        .chapters
        .iter()
        .map(|chapter| (&chapter.inputs, chapter.timeline_start))
        .collect::<Vec<_>>();
    extract_impl(
        &inputs,
        Some(sequence),
        output_dir.as_ref(),
        cancelled,
        &mut progress,
    )
}

/// The container, packet and telemetry passes must observe the same original.
/// Each pass finishes before the next one rewinds the shared file cursor.
struct ExtractionInput<'a> {
    path: &'a Path,
    handle: same_file::Handle,
}

impl<'a> ExtractionInput<'a> {
    fn open(path: &'a Path) -> Result<Self> {
        let handle = File::open(path)
            .and_then(same_file::Handle::from_file)
            .map_err(|error| io_error(path, error))?;
        Ok(Self { path, handle })
    }

    fn reader(&self) -> Result<File> {
        let mut reader = self
            .handle
            .as_file()
            .try_clone()
            .map_err(|error| io_error(self.path, error))?;
        reader
            .rewind()
            .map_err(|error| io_error(self.path, error))?;
        Ok(reader)
    }

    fn metadata(&self) -> Result<fs::Metadata> {
        self.handle
            .as_file()
            .metadata()
            .map_err(|error| io_error(self.path, error))
    }
}

fn extract_impl(
    chapters: &[(&InputSet, Duration)],
    sequence: Option<&RecordingSequence>,
    output_dir: &Path,
    cancelled: &AtomicBool,
    callback: &mut dyn FnMut(ExtractionProgress),
) -> Result<ExtractionReport> {
    let mut bytes = 0_u64;
    let input_count = chapters
        .iter()
        .map(|(inputs, _)| inputs.paths().len())
        .sum();
    for path in chapters.iter().flat_map(|(inputs, _)| inputs.paths()) {
        bytes = bytes
            .checked_add(
                fs::metadata(path)
                    .map_err(|error| io_error(path, error))?
                    .len(),
            )
            .ok_or_else(|| Error::InvalidMedia("input size overflow".into()))?;
    }
    let mut progress = ProgressTracker::new(cancelled, callback, input_count, bytes);
    if sequence.is_some() {
        // Original artifacts are copied once into scratch, then into the shared
        // bundles; compatible playable copies account for the third media pass.
        progress.progress.total_bytes_estimate = bytes.saturating_mul(3);
    }
    progress.check()?;
    let output = prepare_output(output_dir)?;
    let mut staging = StagingDirectory::create(&output)?;
    let mut descriptions = Vec::with_capacity(input_count);
    let mut relative_files = Vec::new();
    let mut warnings = Vec::new();
    let mut stream_count = 0;
    let mut record_count = 0;
    let mut metadata_budget = container::MetadataBudget::default();

    let mut archive = sequence
        .map(|_| archive::SequenceArchive::new(&mut staging))
        .transpose()?;
    let mut continuous = sequence.map(|_| streams::SequenceCopies::new());
    let mut metadata = sequence
        .map(|_| metadata::SequenceMetadata::new(&mut staging))
        .transpose()?;
    let mut index = 0;
    for (chapter_index, (inputs, timeline_start)) in chapters.iter().enumerate() {
        for (input_index, path) in inputs.paths().iter().enumerate() {
            let source = fs::canonicalize(path).map_err(|error| io_error(path, error))?;
            let source_name = manifest_source(&source)?;
            let input = ExtractionInput::open(&source)?;
            inputs.verify_file(input_index, input.handle.as_file())?;
            let before = input.metadata()?;
            let directory = if sequence.is_some() {
                PathBuf::from(".input")
            } else {
                PathBuf::from(format!("input-{index:02}"))
            };
            progress.phase(ExtractionPhase::Container, index)?;
            let destination = staging.create_directory(&directory)?;
            let mut artifacts = InputArtifacts::new(&destination)?;
            // Record partial artifacts on every return, including cancellation.
            let result = (|| -> Result<_> {
                let container = container::extract_container_controlled(
                    &input,
                    &mut artifacts,
                    &mut progress,
                    &mut metadata_budget,
                )?;
                progress.phase(ExtractionPhase::Streams, index)?;
                staging.verify()?;
                artifacts.verify()?;
                let media = streams::extract_streams_controlled(
                    input.reader()?,
                    &mut artifacts,
                    &mut progress,
                    continuous.as_mut().map(|copies| streams::SequenceInput {
                        copies,
                        chapter_index,
                        input_index,
                        timeline_start: *timeline_start,
                        duration: sequence
                            .map(|s| s.chapters[chapter_index].duration)
                            .unwrap_or_default(),
                        staging: &mut staging,
                        expected_videos_per_file: if inputs.paths().len() == 2 { 1 } else { 2 },
                        camera_order: if inputs.paths().len() == 2 {
                            Some(false)
                        } else {
                            sequence.and_then(|s| {
                                s.chapters[chapter_index]
                                    .inspection
                                    .metadata
                                    .reverse_video_track_order
                            })
                        },
                    }),
                )?;

                Ok((container, media))
            })();
            staging.inputs.push(artifacts);
            let (mut container, mut media) = result?;
            let artifacts = staging.inputs.last().expect("current input");
            let references = archive
                .as_mut()
                .map(|archive| {
                    let files = container
                        .files
                        .iter()
                        .chain(&media.files)
                        .cloned()
                        .collect::<Vec<_>>();
                    archive.append(
                        artifacts,
                        chapter_index,
                        input_index,
                        *timeline_start,
                        sequence
                            .map(|s| s.chapters[chapter_index].duration)
                            .unwrap_or_default(),
                        &files,
                        &mut progress,
                    )
                })
                .transpose()?;
            if let (Some(sequence), Some(metadata), Some(references)) =
                (sequence, metadata.as_mut(), references.as_ref())
            {
                let input_metadata = crate::InsvReader::new(input.reader()?)
                    .and_then(|mut reader| reader.metadata())
                    .unwrap_or_else(|error| {
                        warnings.push(format!(
                            "input-{index:02}: metadata timing could not be interpreted: {error}; original records are preserved"
                        ));
                        crate::container::InsvMetadata::default()
                    });
                metadata.append(
                    chapter_index,
                    input_index,
                    &sequence.chapters[chapter_index],
                    &input,
                    artifacts,
                    references,
                    &container.description,
                    &media.description,
                    &input_metadata,
                    &mut progress,
                )?;
            }
            let after = input.metadata()?;
            if before.len() != after.len()
                || before.modified().ok() != after.modified().ok()
                || same_file::Handle::from_path(&source)
                    .map_err(|error| io_error(&source, error))?
                    != input.handle
            {
                return Err(Error::InvalidMedia(format!(
                    "input changed during extraction: {}",
                    source.display()
                )));
            }

            stream_count += media.item_count;
            record_count += container.item_count;
            for component in [&container, &media] {
                if sequence.is_none() {
                    relative_files.extend(component.files.iter().map(|file| directory.join(file)));
                }
                warnings.extend(
                    component
                        .warnings
                        .iter()
                        .map(|warning| format!("input-{index:02}: {warning}")),
                );
            }
            if let Some(references) = &references {
                references.rewrite(&mut container.description);
                references.rewrite(&mut media.description);
                staging.remove_sequence_input(&destination)?;
            }
            let mut description = json!({
                "source": source_name,
                "size": before.len(),
                "chapter_index": chapter_index,
                "input_index": input_index,
                "timeline_start_ns": timeline_start.as_nanos().to_string(),
                "container": container.description,
                "media": media.description,
            });
            if sequence.is_none() {
                description["directory"] = json!(directory);
            }
            descriptions.push(description);
            index += 1;
        }
    }

    progress.phase(ExtractionPhase::Finalizing, index.saturating_sub(1))?;
    staging.verify()?;
    let continuous_description = match continuous {
        Some(copies) => {
            let component = copies.finish(&mut staging)?;
            relative_files.extend(component.files);
            warnings.extend(component.warnings);
            component.description
        }
        None => Value::Null,
    };

    let metadata_description = match (metadata, sequence) {
        (Some(metadata), Some(sequence)) => {
            let component = metadata.finish(&mut staging, sequence, &continuous_description)?;
            relative_files.extend(component.files);
            warnings.extend(component.warnings);
            component.description
        }
        _ => Value::Null,
    };

    let archive_description = match archive {
        Some(archive) => {
            let component = archive.finish()?;
            relative_files.extend(component.files);
            component.description
        }
        None => Value::Null,
    };
    let manifest = json!({
        "schema_version": if sequence.is_some() { 3 } else { 1 },
        "archive": archive_description,
        "inputs": descriptions,
        "continuous_streams": continuous_description,
        "metadata": metadata_description,
        "recording": sequence.map(|sequence| json!({
            "chapter_count": sequence.chapters.len(),
            "duration_ns": sequence.duration.as_nanos().to_string(),
            "complete": sequence.complete,
            "warnings": sequence.warnings,
        })),
        "warnings": warnings,
        "preservation": {
            "encoded_packets": "original demuxed payloads with packet boundaries and timing",
            "playable_copies": "additional stream copies when a compatible muxer is available",
            "container": "original non-mdat boxes and ExtraInfo bytes",
            "scope": "component extraction; not a byte-for-byte backup of unused mdat space",
        },
    });
    let manifest_path = staging.path.join("manifest.json");
    let file = staging.create_file(&manifest_path)?;
    let mut writer = BufWriter::new(file);
    serde_json::to_writer_pretty(&mut writer, &manifest)
        .map_err(|error| Error::Media(format!("serializing extraction manifest: {error}")))?;
    writer
        .write_all(b"\n")
        .and_then(|()| writer.flush())
        .map_err(|error| io_error(&manifest_path, error))?;
    drop(writer);
    relative_files.push(PathBuf::from("manifest.json"));
    relative_files.sort();
    progress.check()?;
    staging.publish(&output)?;
    progress.progress.completed = true;
    progress.emit(true);

    Ok(ExtractionReport {
        manifest_path: output.join("manifest.json"),
        files: relative_files
            .iter()
            .map(|file| output.join(file))
            .collect(),
        output_dir: output,
        input_count,
        stream_count,
        record_count,
        warnings,
    })
}

// Keep the schema's exact canonical source name. Serializing a non-UTF-8
// Path inside json! would panic after the entire input had been copied.
fn manifest_source(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| {
        Error::InvalidMedia("extraction manifest requires UTF-8 source paths".into())
    })
}

fn validate_empty_target(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.is_dir() || metadata.file_type().is_symlink() {
                return Err(Error::InvalidMedia(format!(
                    "extraction target must be an absent or empty directory: {}",
                    path.display()
                )));
            }
            if fs::read_dir(path)
                .map_err(|error| io_error(path, error))?
                .next()
                .transpose()
                .map_err(|error| io_error(path, error))?
                .is_some()
            {
                return Err(Error::InvalidMedia(format!(
                    "extraction target is not empty: {}",
                    path.display()
                )));
            }
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io_error(path, error)),
    }
}

fn prepare_output(path: &Path) -> Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| Error::InvalidMedia("extraction target must name a directory".into()))?;
    validate_empty_target(path)?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
    Ok(fs::canonicalize(parent)
        .map_err(|error| io_error(parent, error))?
        .join(name))
}

struct StagingDirectory {
    path: PathBuf,
    identity: same_file::Handle,
    // Fixed metadata, continuous copies and active input directories. Never
    // keep a handle per chapter, packet or extracted record.
    entries: BTreeMap<PathBuf, same_file::Handle>,
    inputs: Vec<InputArtifacts>,
    cleanup_on_drop: bool,
}

impl StagingDirectory {
    fn create(output: &Path) -> Result<Self> {
        static NEXT_STAGING_ID: AtomicU64 = AtomicU64::new(0);
        let parent = output.parent().ok_or_else(|| {
            Error::InvalidMedia("extraction target has no parent directory".into())
        })?;
        for _ in 0..128 {
            let id = NEXT_STAGING_ID.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(
                ".insta360-extract-{}-{id}.part",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => {
                    let identity = same_file::Handle::from_path(&path)
                        .map_err(|error| io_error(&path, error))?;
                    return Ok(Self {
                        path,
                        identity,
                        entries: BTreeMap::new(),
                        inputs: Vec::new(),
                        cleanup_on_drop: true,
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(io_error(&path, error)),
            }
        }
        Err(Error::Media(
            "could not allocate an extraction staging directory".into(),
        ))
    }

    fn verify(&self) -> Result<()> {
        crate::staging::verify(&self.path, &self.identity)?;
        for (path, identity) in &self.entries {
            crate::staging::verify(path, identity)?;
        }
        Ok(())
    }

    // A cancellation can arrive before exclusive creation discovers a name
    // collision. Check for additions as well as replacements before moving or
    // deleting the tree. Check per-input contents separately from the fixed
    // recording-wide directories and continuous stream copies.
    fn verify_output(&self) -> Result<()> {
        self.verify()?;
        for input in &self.inputs {
            input.verify()?;
        }
        let directories = std::iter::once(self.path.as_path())
            .chain(self.entries.keys().filter_map(|path| path.parent()))
            .collect::<BTreeSet<_>>();
        for directory in directories {
            for entry in fs::read_dir(directory).map_err(|error| io_error(directory, error))? {
                let path = entry.map_err(|error| io_error(directory, error))?.path();
                if !self.entries.contains_key(&path) {
                    return Err(Error::Media(format!(
                        "unexpected entry in extraction staging directory: {}",
                        path.display()
                    )));
                }
            }
        }
        Ok(())
    }

    fn create_directory(&mut self, directory: &Path) -> Result<PathBuf> {
        self.verify()?;
        let path = self.path.join(directory);
        fs::create_dir(&path).map_err(|error| self.creation_error(&path, error))?;
        let identity =
            same_file::Handle::from_path(&path).map_err(|error| io_error(&path, error))?;
        self.entries.insert(path.clone(), identity);
        Ok(path)
    }

    fn create_file(&mut self, path: &Path) -> Result<File> {
        let file = File::create_new(path).map_err(|error| self.creation_error(path, error))?;
        let identity = file
            .try_clone()
            .and_then(same_file::Handle::from_file)
            .map_err(|error| io_error(path, error))?;
        self.entries.insert(path.to_owned(), identity);
        Ok(file)
    }

    fn creation_error(&mut self, path: &Path, error: std::io::Error) -> Error {
        // A new entry inside our staging tree may be someone else's only copy.
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            self.cleanup_on_drop = false;
        }
        io_error(path, error)
    }

    fn discard_file(&mut self, path: &Path) -> Result<()> {
        let original = self
            .entries
            .get(path)
            .ok_or_else(|| Error::Media("cannot discard an untracked continuous stream".into()))?;
        crate::staging::verify(&self.path, &self.identity)?;
        crate::staging::verify(path, original)?;
        fs::remove_file(path).map_err(|error| io_error(path, error))?;
        self.entries.remove(path);
        Ok(())
    }

    fn remove_sequence_input(&mut self, path: &Path) -> Result<()> {
        self.verify()?;
        let input = self.inputs.last().expect("active sequence input");
        input.verify()?;
        self.inputs.pop();
        self.entries.remove(path).expect("active sequence input");
        fs::remove_dir_all(path).map_err(|error| io_error(path, error))
    }

    fn publish(mut self, output: &Path) -> Result<()> {
        self.verify_output()?;
        if validate_empty_target(output)? {
            // remove_dir succeeds only while the target is still empty.
            fs::remove_dir(output).map_err(|error| io_error(output, error))?;
        }
        // Release child handles before moving their parent on Windows.
        #[cfg(windows)]
        {
            self.inputs.clear();
            self.entries.clear();
        }
        fs::rename(&self.path, output).map_err(|error| io_error(output, error))?;
        self.cleanup_on_drop = false;
        Ok(())
    }
}

impl Drop for StagingDirectory {
    fn drop(&mut self) {
        // A panicking progress callback may unwind before the active input
        // inventory is registered. Its contents cannot be assumed to be ours.
        if self.cleanup_on_drop && !std::thread::panicking() && self.verify_output().is_ok() {
            self.inputs.clear();
            self.entries.clear();
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[cfg(unix)]
    #[test]
    fn a_non_utf8_source_is_a_manifest_error() {
        use std::os::unix::ffi::OsStrExt;

        let source = Path::new(std::ffi::OsStr::from_bytes(b"clip-\xff.insv"));
        assert!(matches!(
            manifest_source(source),
            Err(Error::InvalidMedia(reason)) if reason.contains("UTF-8")
        ));
    }

    #[test]
    fn refuses_nonempty_targets_and_cleans_failed_attempts() {
        let temp = tempdir().expect("tempdir");
        let source = temp.path().join("invalid.insv");
        fs::write(&source, b"not a movie").expect("input");
        let inputs = InputSet::new(vec![source]).expect("inputs");
        let output = temp.path().join("output");
        fs::create_dir(&output).expect("output");
        let existing = output.join("keep.txt");
        fs::write(&existing, b"keep me").expect("existing file");
        assert!(extract(&inputs, &output).is_err());
        assert_eq!(fs::read(&existing).expect("existing remains"), b"keep me");
        fs::remove_file(&existing).expect("empty output");
        assert!(extract(&inputs, &output).is_err());
        assert!(output.is_dir());
        assert_eq!(fs::read_dir(&output).expect("output contents").count(), 0);
        assert_eq!(fs::read_dir(temp.path()).expect("no staging").count(), 2);
    }

    #[test]
    fn discarding_a_continuous_copy_checks_ownership_and_releases_the_name() {
        let temp = tempdir().unwrap();
        let mut staging = StagingDirectory::create(&temp.path().join("out")).unwrap();
        let path = staging.path.join("camera_A.mp4");
        drop(staging.create_file(&path).unwrap());
        staging.discard_file(&path).unwrap();
        assert!(!path.exists());
        staging.verify().unwrap();

        drop(staging.create_file(&path).unwrap());
        fs::rename(&path, temp.path().join("moved")).unwrap();
        fs::write(&path, b"keep").unwrap();
        assert!(staging.discard_file(&path).is_err());
        drop(staging);
        assert_eq!(fs::read(&path).unwrap(), b"keep");
    }

    #[test]
    fn extraction_preserves_replaced_staging_directories() {
        for publish in [true, false] {
            let temp = tempdir().unwrap();
            let output = temp.path().join("output");
            let staging = StagingDirectory::create(&output).unwrap();
            fs::rename(&staging.path, temp.path().join("moved")).unwrap();
            fs::create_dir(&staging.path).unwrap();
            let replacement = staging.path.join("unrelated");
            fs::write(&replacement, b"keep").unwrap();
            if publish {
                assert!(staging.publish(&output).is_err());
            } else {
                drop(staging);
            }
            assert!(!output.exists());
            assert_eq!(fs::read(replacement).unwrap(), b"keep");
        }
    }

    #[test]
    fn publishes_only_complete_staging_and_preserves_new_target_contents() {
        let temp = tempdir().expect("tempdir");
        let output = temp.path().join("output");
        let mut staging = StagingDirectory::create(&output).expect("staging");
        staging
            .create_file(&staging.path.join("done"))
            .unwrap()
            .write_all(b"complete")
            .expect("artifact");
        assert!(!output.exists());
        staging.publish(&output).expect("publish");
        assert_eq!(
            fs::read(output.join("done")).expect("artifact"),
            b"complete"
        );
        let second = StagingDirectory::create(&output).expect("another staging");
        let second_path = second.path.clone();
        assert!(second.publish(&output).is_err());
        assert!(!second_path.exists());
        assert!(output.join("done").exists());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_targets_including_dangling_links() {
        let temp = tempdir().expect("tempdir");
        let real = temp.path().join("real");
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).expect("dangling link");
        assert!(prepare_output(&link).is_err());
        fs::create_dir(&real).expect("real");
        assert!(prepare_output(&link).is_err());
    }
}
