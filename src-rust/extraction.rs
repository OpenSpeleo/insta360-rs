//! Lossless encoded-stream and metadata extraction without decoding or stitching.

use std::fs::{self, File};
use std::io::{BufWriter, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use self::artifacts::Artifacts;
use crate::error::io_error;
use crate::staging::{DirectoryPlan, OutputDirectory};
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
    ExtractionDestination::new(output_dir.as_ref())?.extract(inputs)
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
        ExtractionDestination::new(output_dir.as_ref())?,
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
    progress: impl FnMut(ExtractionProgress),
) -> Result<ExtractionReport> {
    ExtractionDestination::new(output_dir.as_ref())?.extract_sequence(sequence, cancelled, progress)
}

/// A selected extraction target and its enclosing directory. Capture this
/// before discovering inputs if discovery and extraction happen separately.
pub struct ExtractionDestination {
    target: PathBuf,
    parent: DirectoryPlan,
    original: Option<OutputDirectory>,
}

impl ExtractionDestination {
    /// Remember the selected parent and an absent or empty real target without
    /// creating anything. Missing parent directories are created only at use.
    pub fn new(path: &Path) -> Result<Self> {
        let name = path
            .file_name()
            .ok_or_else(|| Error::InvalidMedia("extraction target must name a directory".into()))?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let parent = std::path::absolute(parent).map_err(|e| io_error(parent, e))?;
        let target = parent.join(name);
        let parent = DirectoryPlan::new(&parent).map_err(|e| io_error(&parent, e))?;
        let selected = parent.child(name).map_err(|e| {
            if target
                .symlink_metadata()
                .is_ok_and(|m| !m.is_dir() || m.is_symlink())
            {
                Error::InvalidMedia(format!(
                    "extraction target must be an absent or empty directory: {}",
                    target.display()
                ))
            } else {
                io_error(&target, e)
            }
        })?;
        let original = selected.existing().map_err(|e| io_error(&target, e))?;
        if original.is_some()
            && fs::read_dir(&target)
                .and_then(|mut entries| entries.next().transpose())
                .map_err(|e| io_error(&target, e))?
                .is_some()
        {
            return Err(Error::InvalidMedia(format!(
                "extraction target is not empty: {}",
                target.display()
            )));
        }
        Ok(Self {
            target,
            parent,
            original,
        })
    }

    /// Extract one input set to this selected destination.
    pub fn extract(self, inputs: &InputSet) -> Result<ExtractionReport> {
        extract_impl(
            &[(inputs, Duration::ZERO)],
            None,
            self,
            &AtomicBool::new(false),
            &mut |_| {},
        )
    }

    /// Unpack a sequence into this selected destination after discovery.
    pub fn extract_sequence(
        self,
        sequence: &RecordingSequence,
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
        extract_impl(&inputs, Some(sequence), self, cancelled, &mut progress)
    }
}

/// The container, packet and telemetry passes must observe the same original.
/// Each pass finishes before the next one rewinds the shared file cursor.
struct ExtractionInput<'a> {
    path: &'a Path,
    handle: same_file::Handle,
}

impl<'a> ExtractionInput<'a> {
    fn open(path: &'a Path) -> Result<Self> {
        let handle = crate::container::open_original(path)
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
    destination: ExtractionDestination,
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
    let mut staging = StagingDirectory::prepare(destination)?;
    let mut descriptions = Vec::with_capacity(input_count);
    let mut relative_files = Vec::new();
    let mut warnings = Vec::new();
    let mut stream_count = 0;
    let mut record_count = 0;
    let mut metadata_budget = container::MetadataBudget::default();

    let mut archive = sequence
        .map(|_| archive::SequenceArchive::new(&mut staging.outputs))
        .transpose()?;
    let mut continuous = sequence.map(|_| streams::SequenceCopies::new());
    let mut metadata = sequence
        .map(|_| metadata::SequenceMetadata::new(&mut staging.outputs))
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
            // Register before any callback, so partial input trees remain inventoried.
            staging
                .inputs
                .push(staging.outputs.create_input(&directory)?);
            let artifacts = staging.inputs.last_mut().expect("active input");
            let mut container = container::extract_container_controlled(
                &input,
                artifacts,
                &mut progress,
                &mut metadata_budget,
            )?;
            progress.phase(ExtractionPhase::Streams, index)?;
            staging.outputs.verify(&staging.inputs)?;
            let artifacts = staging.inputs.last_mut().expect("active input");
            let mut media = streams::extract_streams_controlled(
                input.reader()?,
                artifacts,
                &mut progress,
                continuous.as_mut().map(|copies| streams::SequenceInput {
                    copies,
                    chapter_index,
                    input_index,
                    timeline_start: *timeline_start,
                    duration: sequence
                        .map(|s| s.chapters[chapter_index].duration)
                        .unwrap_or_default(),
                    staging: &mut staging.outputs,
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
                || ExtractionInput::open(&source)?.handle != input.handle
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
                staging.remove_sequence_input()?;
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

    let mut describe = |component: ComponentExtraction| {
        relative_files.extend(component.files);
        warnings.extend(component.warnings);
        component.description
    };
    let archive_description = match archive {
        Some(archive) => describe(archive.finish(&mut staging.outputs)?),
        None => Value::Null,
    };
    progress.phase(ExtractionPhase::Finalizing, index.saturating_sub(1))?;
    staging.verify()?;
    let continuous_description = match continuous {
        Some(copies) => {
            let component = copies.finish(&mut staging.outputs)?;
            describe(component)
        }
        None => Value::Null,
    };

    let metadata_description = match (metadata, sequence) {
        (Some(metadata), Some(sequence)) => {
            let component =
                metadata.finish(&mut staging.outputs, sequence, &continuous_description)?;
            describe(component)
        }
        _ => Value::Null,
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
    let manifest_path = staging.outputs.root.join("manifest.json");
    let file = staging.outputs.create(Path::new("manifest.json"))?;
    let mut writer = BufWriter::new(file);
    serde_json::to_writer_pretty(&mut writer, &manifest)
        .map_err(|error| Error::Media(format!("serializing extraction manifest: {error}")))?;
    writer
        .write_all(b"\n")
        .map_err(|error| io_error(&manifest_path, error))?;
    staging.outputs.finish_buffered(writer)?;
    relative_files.push(PathBuf::from("manifest.json"));
    relative_files.sort();
    progress.check()?;
    let output = staging.publish()?;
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

/// One owner for the entire extraction including the original target state.
/// The two inventories are disjoint so a single demux can write both.
struct StagingDirectory {
    target: PathBuf,
    original: Option<OutputDirectory>,
    outputs: Artifacts,
    inputs: Vec<Artifacts>,
    preserve: bool,
}

impl StagingDirectory {
    #[cfg(test)]
    fn create(output: &Path) -> Result<Self> {
        Self::prepare(ExtractionDestination::new(output)?)
    }

    fn prepare(destination: ExtractionDestination) -> Result<Self> {
        static NEXT_STAGING_ID: AtomicU64 = AtomicU64::new(0);
        let target = destination.target;
        let parent = destination
            .parent
            .prepare()
            .map_err(|e| io_error(&target, e))?;
        #[cfg(target_os = "macos")]
        parent
            .require_publication()
            .map_err(|e| io_error(&target, e))?;
        let original = destination.original;
        if let Some(directory) = &original {
            directory.checked().map_err(|e| io_error(&target, e))?;
        } else {
            match target.symlink_metadata() {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(io_error(&target, e)),
                Ok(_) => {
                    return Err(Error::Media(
                        "extraction destination changed during discovery".into(),
                    ))
                }
            }
        }
        for _ in 0..128 {
            let id = NEXT_STAGING_ID.fetch_add(1, Ordering::Relaxed);
            let name = format!(".insta360-extract-{}-{id}.part", std::process::id());
            let path = parent.path().join(&name);
            if path == target {
                continue;
            }
            match parent.create_child(name.as_ref()) {
                Ok(directory) => {
                    return Ok(Self {
                        target,
                        original,
                        outputs: Artifacts::new(directory),
                        inputs: Vec::new(),
                        preserve: false,
                    })
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(io_error(&path, e)),
            }
        }
        Err(Error::Media(
            "could not allocate an extraction staging directory".into(),
        ))
    }

    fn verify(&self) -> Result<()> {
        self.outputs.verify(&self.inputs)
    }

    fn remove_sequence_input(&mut self) -> Result<()> {
        self.verify()?;
        let input = self.inputs.last_mut().expect("active input");
        input.require_finished()?;
        input.remove_verified()?;
        self.inputs.pop();
        Ok(())
    }

    fn publish(mut self) -> Result<PathBuf> {
        self.outputs.require_finished()?;
        for input in &self.inputs {
            input.require_finished()?;
        }
        self.verify()?;
        let directory = self.outputs.directory();
        let published = directory
            .resolved()
            .with_file_name(self.target.file_name().expect("selected target"));
        self.outputs
            .check_relocation(&self.inputs, &self.target, &published)?;
        #[cfg(windows)]
        let tree = self
            .original
            .as_ref()
            .map(|_| self.outputs.tree(&self.inputs))
            .transpose()
            .map_err(|e| io_error(&self.target, e))?;
        if let Err(error) = directory.publish_tree(
            &self.target,
            self.original.as_ref(),
            #[cfg(windows)]
            tree,
        ) {
            // Incomplete recovery leaves material in both trees. Preserve
            // each tree for inspection, even the entries still in staging.
            #[cfg(windows)]
            if crate::staging::Tree::recovery_incomplete(&error) {
                self.preserve = true;
            }
            return Err(io_error(&self.target, error));
        }
        self.preserve = true;
        Ok(published)
    }
}

impl Drop for StagingDirectory {
    fn drop(&mut self) {
        if self.preserve {
            return;
        }
        for input in self.inputs.iter_mut().rev() {
            let _ = input.remove_verified();
        }
        let _ = self.outputs.remove_verified();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn completed(inventory: &mut Artifacts, name: &str, bytes: &[u8]) {
        let mut file = inventory.create(Path::new(name)).unwrap();
        file.write_all(bytes).unwrap();
        inventory.finish(file).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn relocated_tree_rejects_an_unreachable_manifest_or_deeper_member() {
        for existing in [false, true] {
            for manifest_fits in [false, true] {
                let root = tempdir().unwrap();
                let parent = crate::staging::tests::directory_near_path_limit(root.path(), 235);
                let target = parent.join("x".repeat(if manifest_fits { 219 } else { 225 }));
                let original = existing.then(|| {
                    fs::create_dir(&target).unwrap();
                    OutputDirectory::open(&target).unwrap()
                });
                let mut stage = StagingDirectory::create(&target).unwrap();
                completed(&mut stage.outputs, "manifest.json", b"{}");
                if manifest_fits {
                    let mut input = stage.outputs.create_input(Path::new("input-00")).unwrap();
                    completed(&mut input, "streams/packets", b"packets");
                    stage.inputs.push(input);
                }
                assert!(stage.publish().is_err());
                assert_eq!(fs::read_dir(parent).unwrap().count(), usize::from(existing));
                if let Some(original) = original {
                    original.checked().unwrap();
                    assert_eq!(fs::read_dir(target).unwrap().count(), 0);
                }
            }
        }
    }

    #[test]
    fn discovery_preserves_the_selection_including_missing_parents() {
        for existing in [false, true] {
            let temp = tempdir().unwrap();
            let parent = temp.path().join("chosen");
            let target = parent.join("unpacked");
            if existing {
                fs::create_dir_all(&target).unwrap();
            }
            let destination = ExtractionDestination::new(&target).unwrap();
            assert_eq!(parent.exists(), existing);
            if existing {
                fs::rename(&parent, temp.path().join("moved")).unwrap();
            }
            fs::create_dir(&parent).unwrap();
            if existing {
                fs::rename(temp.path().join("moved/unpacked"), &target).unwrap();
            }
            assert!(StagingDirectory::prepare(destination).is_err());
            assert_eq!(target.exists(), existing);
            assert_eq!(
                fs::read_dir(&parent).unwrap().count(),
                usize::from(existing)
            );
        }
    }

    #[test]
    fn aborted_buffered_writer_never_supplies_completion_evidence() {
        let temp = tempdir().unwrap();
        let target = temp.path().join("unpacked");
        let mut staging = StagingDirectory::create(&target).unwrap();
        let mut writer = BufWriter::new(staging.outputs.create(Path::new("payload.bin")).unwrap());
        writer.write_all(b"interrupted").unwrap();
        drop(writer);
        completed(&mut staging.outputs, "manifest.json", b"{}");
        assert!(staging.publish().is_err());
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
    }

    #[test]
    fn sealed_entries_cannot_be_adopted_by_another_inventory() {
        let temp = tempdir().unwrap();
        let target = temp.path().join("unpacked");
        let mut staging = StagingDirectory::create(&target).unwrap();
        let mut input = staging.outputs.create_input(Path::new("input")).unwrap();
        let file = input.create(Path::new("payload.bin")).unwrap();
        assert!(staging.outputs.register(file.finish().unwrap()).is_err());
        staging.inputs.push(input);
        assert!(staging.publish().is_err());
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
    }

    #[test]
    fn child_publication_preserves_the_target_and_moves_the_marker_last() {
        for fail in [false, true] {
            let temp = tempdir().unwrap();
            let target = temp.path().join("unpacked");
            fs::create_dir(&target).unwrap();
            let mut staging = StagingDirectory::create(&target).unwrap();
            let mut input = staging.outputs.create_input(Path::new("input")).unwrap();
            completed(&mut input, "streams/index", b"packets");
            staging.inputs.push(input);
            completed(&mut staging.outputs, "video.mp4", b"video");
            completed(&mut staging.outputs, "manifest.json", b"{}");
            let original = staging.original.as_ref().unwrap();
            let staged = &staging.outputs.root;
            staging.verify().unwrap();
            let tree = staging.outputs.tree(&staging.inputs).unwrap();
            if fail {
                fs::write(staged.join("manifest.json"), b"changed").unwrap();
            }
            let result = tree.publish(staging.outputs.directory(), original);
            original.checked().unwrap();
            if fail {
                assert!(result.is_err());
                assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
                assert_eq!(
                    fs::read(staged.join("input/streams/index")).unwrap(),
                    b"packets"
                );
                assert_eq!(fs::read(staged.join("video.mp4")).unwrap(), b"video");
                assert_eq!(fs::read(staged.join("manifest.json")).unwrap(), b"changed");
            } else {
                result.unwrap();
                assert!(!staged.exists());
                assert_eq!(fs::read_dir(&target).unwrap().count(), 3);
                assert_eq!(fs::read(target.join("manifest.json")).unwrap(), b"{}");
                assert_eq!(fs::read(target.join("video.mp4")).unwrap(), b"video");
                assert_eq!(
                    fs::read(target.join("input/streams/index")).unwrap(),
                    b"packets"
                );
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn sharing_violation_on_the_marker_rolls_back_without_replacing_the_target() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
        let temp = tempdir().unwrap();
        let target = temp.path().join("unpacked");
        fs::create_dir(&target).unwrap();
        let original = OutputDirectory::open(&target).unwrap();
        let mut staging = StagingDirectory::create(&target).unwrap();
        completed(&mut staging.outputs, "video.mp4", b"video");
        completed(&mut staging.outputs, "manifest.json", b"{}");
        let marker = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(staging.outputs.root.join("manifest.json"))
            .unwrap();
        assert!(staging.publish().is_err());
        original.checked().unwrap();
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
        drop(marker);
    }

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
        let path = staging.outputs.root.join("camera_A.mp4");
        drop(staging.outputs.create(Path::new("camera_A.mp4")).unwrap());
        staging.outputs.discard(Path::new("camera_A.mp4")).unwrap();
        assert!(!path.exists());
        staging.verify().unwrap();

        let writer = staging.outputs.create(Path::new("camera_A.mp4")).unwrap();
        fs::rename(&path, temp.path().join("moved")).unwrap();
        fs::write(&path, b"keep").unwrap();
        drop(writer);
        assert!(staging.outputs.discard(Path::new("camera_A.mp4")).is_err());
        drop(staging);
        assert_eq!(fs::read(&path).unwrap(), b"keep");
    }

    #[test]
    fn rollback_cleans_verified_siblings_of_an_uncertain_tree() {
        let temp = tempdir().unwrap();
        let target = temp.path().join("output");
        let mut staging = StagingDirectory::create(&target).unwrap();
        let root = staging.outputs.root.clone();
        for input in ["input-00", "input-01"] {
            let mut inventory = staging.outputs.create_input(Path::new(input)).unwrap();
            completed(&mut inventory, "streams/packets", b"private media");
            completed(&mut inventory, "metadata/record", b"private metadata");
            staging.inputs.push(inventory);
        }
        completed(&mut staging.outputs, "manifest.json", b"{}");
        let foreign = root.join("input-00/streams/foreign");
        fs::write(&foreign, b"keep").unwrap();
        let changed = root.join("input-00/streams/packets");
        fs::write(&changed, b"external edit").unwrap();
        assert!(staging.publish().is_err());
        assert!(!target.exists());
        assert_eq!(fs::read(foreign).unwrap(), b"keep");
        assert_eq!(fs::read(changed).unwrap(), b"external edit");
        assert!(!root.join("input-01").exists());
        assert!(!root.join("input-00/metadata").exists());
        assert!(!root.join("manifest.json").exists());
    }

    #[test]
    fn extraction_preserves_replaced_staging_directories() {
        for publish in [true, false] {
            let temp = tempdir().unwrap();
            let output = temp.path().join("output");
            let staging = StagingDirectory::create(&output).unwrap();
            fs::rename(&staging.outputs.root, temp.path().join("moved")).unwrap();
            fs::create_dir(&staging.outputs.root).unwrap();
            let replacement = staging.outputs.root.join("unrelated");
            fs::write(&replacement, b"keep").unwrap();
            if publish {
                assert!(staging.publish().is_err());
            } else {
                drop(staging);
            }
            assert!(!output.exists());
            assert_eq!(fs::read(replacement).unwrap(), b"keep");
        }
    }

    #[test]
    fn extraction_rejects_an_intact_tree_moved_into_a_replacement_parent() {
        for publish in [true, false] {
            let temp = tempdir().unwrap();
            let parent = temp.path().join("parent");
            let moved = temp.path().join("moved");
            let target = parent.join("output");
            let mut stage = StagingDirectory::create(&target).unwrap();
            let root = stage.outputs.root.clone();
            stage
                .inputs
                .push(stage.outputs.create_input(Path::new("input")).unwrap());
            let mut data = stage.inputs[0].create(Path::new("data")).unwrap();
            data.write_all(b"preserve").unwrap();
            stage.inputs[0].finish(data).unwrap();
            fs::rename(&parent, &moved).unwrap();
            fs::create_dir(&parent).unwrap();
            fs::rename(moved.join(root.file_name().unwrap()), &root).unwrap();
            if publish {
                assert!(stage.publish().is_err());
            } else {
                assert!(stage.inputs[0].create(Path::new("new")).is_err());
                drop(stage);
            }
            assert!(!target.exists());
            assert_eq!(fs::read(root.join("input/data")).unwrap(), b"preserve");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn extraction_rename_failure_preserves_the_original_empty_directory() {
        use std::process::Command;

        let temp = tempdir().unwrap();
        let target = temp.path().join("output");
        fs::create_dir(&target).unwrap();
        let original = OutputDirectory::open(&target).unwrap();
        let stage = StagingDirectory::create(&target).unwrap();
        let root = stage.outputs.root.clone();
        // The user's immutable flag prevents renaming the source even when
        // removing the destination would succeed.
        let set_flags = |flags: &str| {
            assert!(Command::new("/usr/bin/chflags")
                .arg(flags)
                .arg(&root)
                .status()
                .unwrap()
                .success());
        };
        set_flags("uchg");
        let result = stage.publish();
        set_flags("nouchg");
        assert!(result.is_err());
        original.checked().unwrap();
        assert!(fs::read_dir(&target).unwrap().next().is_none());
    }

    #[test]
    fn publication_requires_the_original_empty_target_or_continued_absence() {
        for existed in [false, true] {
            let temp = tempdir().unwrap();
            let target = temp.path().join("export");
            if existed {
                fs::create_dir(&target).unwrap();
            }
            let mut stage = StagingDirectory::create(&target).unwrap();
            let staging = stage.outputs.root.clone();
            let data = stage.outputs.create(Path::new("data")).unwrap();
            stage.outputs.finish(data).unwrap();
            if existed {
                fs::rename(&target, temp.path().join("moved")).unwrap();
            }
            fs::create_dir(&target).unwrap();
            let replacement = OutputDirectory::open(&target).unwrap();
            assert!(stage.publish().is_err());
            replacement.checked().unwrap();
            assert!(fs::read_dir(&target).unwrap().next().is_none());
            assert!(!staging.exists());
        }
    }

    #[test]
    fn a_late_entry_after_verification_cannot_be_recursively_removed() {
        let temp = tempdir().unwrap();
        let root = temp.path().join("private");
        let mut inventory = Artifacts::fixture(&root);
        let writer = inventory.create(Path::new("nested/registered")).unwrap();
        inventory.finish(writer).unwrap();
        inventory.verify(&[]).unwrap();
        fs::write(root.join("nested/late"), b"keep").unwrap();
        assert!(inventory.remove_verified().is_err());
        assert_eq!(fs::read(root.join("nested/late")).unwrap(), b"keep");
    }

    #[test]
    fn publishes_only_complete_staging_and_preserves_new_target_contents() {
        let temp = tempdir().expect("tempdir");
        let output = temp.path().join("output");
        let mut staging = StagingDirectory::create(&output).expect("staging");
        let mut writer = staging.outputs.create(Path::new("done")).unwrap();
        writer.write_all(b"complete").expect("artifact");
        staging.outputs.finish(writer).unwrap();
        completed(&mut staging.outputs, "manifest.json", b"{}");
        assert!(!output.exists());
        staging.publish().expect("publish");
        assert_eq!(
            fs::read(output.join("done")).expect("artifact"),
            b"complete"
        );
        let late = temp.path().join("late");
        let second = StagingDirectory::create(&late).expect("another staging");
        let second_path = second.outputs.root.clone();
        fs::create_dir(&late).unwrap();
        fs::write(late.join("other"), b"unrelated").unwrap();
        assert!(second.publish().is_err());
        assert_eq!(fs::read(late.join("other")).unwrap(), b"unrelated");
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
        assert!(ExtractionDestination::new(&link).is_err());
        fs::create_dir(&real).expect("real");
        assert!(ExtractionDestination::new(&link).is_err());
    }
}
