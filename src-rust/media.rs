//! Optional high-level media decoding and export.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender};
use serde::{Deserialize, Serialize};

use crate::{
    BackendReport, EquirectangularProjection, ExportResult, FrameSelection, GpuAdapterInfo,
    ImageExportOptions, InputSet, RecordingSequence, Result, StitchConfig, VideoExportOptions,
};

#[cfg(feature = "cli")]
pub mod cli;
mod destination;
use crate::staging::DirectoryPlan;
pub use destination::{PublishedVideo, VideoDestination};
mod mux_output;
pub(crate) use mux_output::MuxOutput;
mod pipeline;
mod pipeline_impl;
mod stabilization;

#[cfg(feature = "ai-stitching")]
pub use pipeline_impl::StillColorPlus;

pub use pipeline_impl::{
    inspect_frame_dimensions, inspect_video_bit_depth, inspect_video_bit_depth_with_cancel,
    resolve_chapter_calibration, validate_color_metadata, FrameCalibrationInfo, FrameDimensions,
    FrameRenderInfo, FrameStitchPlan, NativeColorProcessor, RecordingFrameRenderer, RenderedFrame,
};

pub use stabilization::{
    inspect_motion_support, inspect_motion_support_for, inspect_motion_support_in_range,
    ChapterMotionMetadata, MetadataCaptureTiming, MetadataMotionObservation, MetadataMotionSegment,
    MotionSelection, MotionSupport, MotionUnavailable,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ExportPhase {
    Probing,
    Decoding,
    Stitching,
    Encoding,
    Finalizing,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExportProgress {
    pub phase: ExportPhase,
    pub completed: u64,
    pub total: Option<u64>,
    pub media_time: Option<Duration>,
    pub elapsed: Duration,
    pub estimated_remaining: Option<Duration>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ExportEvent {
    Progress(ExportProgress),
    /// Emitted when a renderer is prepared and pinned for an export attempt.
    /// `Auto` may emit it again after restarting a failed GPU attempt on CPU.
    BackendSelected(Box<BackendReport>),
    /// The encoder successfully opened for this attempt (not merely compiled in).
    EncoderSelected(EncoderReport),
    /// Describes the established motion profile and timing strategy for this attempt.
    StabilizationPrepared(String),
    Warning(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncoderReport {
    /// Actual encoder input precision after opening the codec.
    #[serde(default)]
    pub bit_depth: crate::VideoBitDepth,
    pub name: String,
    pub hardware: bool,
    pub audio_tracks: usize,
}

/// Validated source and output properties for an export panel. Encoder names
/// are candidates; `EncoderSelected` reports the one that actually opens.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VideoPreflight {
    /// Planned precision. Automatic selection can fall back at encoder open.
    #[serde(default)]
    pub bit_depth: crate::VideoBitDepth,
    pub projection: EquirectangularProjection,
    pub duration: Duration,
    pub frame_rate: f64,
    pub chapter_count: usize,
    pub audio_tracks: usize,
    pub encoder_candidates: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaCapabilities {
    /// Independent MNN inference is compiled into this build.
    pub underwater_ai_compiled: bool,
    pub image_export: bool,
    pub video_export: bool,
    pub gpu_compiled: bool,
    pub gpu_available: bool,
    pub gpu_adapters: Vec<GpuAdapterInfo>,
    pub gpu_unavailable_reason: Option<String>,
    pub hevc_encoders: Vec<String>,
}

impl MediaCapabilities {
    pub fn detect() -> Self {
        let initialized = ffmpeg_next::init().is_ok();
        let hevc_encoders = if initialized {
            [
                "hevc_videotoolbox",
                "hevc_mf",
                "hevc_nvenc",
                "hevc_amf",
                "hevc_vaapi",
                "libkvazaar",
                "libx265",
            ]
            .into_iter()
            .filter(|name| ffmpeg_next::encoder::find_by_name(name).is_some())
            .map(str::to_owned)
            .collect()
        } else {
            Vec::new()
        };

        #[cfg(feature = "gpu")]
        let gpu_adapters = crate::gpu::available_adapters();
        #[cfg(not(feature = "gpu"))]
        let gpu_adapters = Vec::new();
        let gpu_available = !gpu_adapters.is_empty();
        let gpu_unavailable_reason = if gpu_available {
            None
        } else if cfg!(feature = "gpu") {
            Some("no compatible GPU adapter was found".to_owned())
        } else {
            Some("this build was compiled without GPU support".to_owned())
        };

        Self {
            underwater_ai_compiled: cfg!(feature = "underwater-ai"),
            image_export: initialized,
            video_export: !hevc_encoders.is_empty(),
            gpu_compiled: cfg!(feature = "gpu"),
            gpu_available,
            gpu_adapters,
            gpu_unavailable_reason,
            hevc_encoders,
        }
    }
}

/// Configured high-level exporter.
#[derive(Clone, Debug)]
pub struct Exporter {
    inputs: InputSet,
    sequence: Option<RecordingSequence>,
    config: StitchConfig,
}

impl Exporter {
    pub fn new(inputs: InputSet, config: StitchConfig) -> Result<Self> {
        config.stabilization.validate_capabilities()?;
        if let Some(projection) = config.projection {
            projection.validate()?;
        }
        Ok(Self {
            inputs,
            sequence: None,
            config,
        })
    }

    /// Configures one output across ordered, validated recording chapters.
    /// Processes available original chapters without claiming whole-recording coverage.
    pub fn from_sequence(sequence: RecordingSequence, config: StitchConfig) -> Result<Self> {
        let inputs = sequence
            .chapters
            .first()
            .ok_or_else(|| crate::Error::InvalidMedia("recording sequence is empty".into()))?
            .inputs
            .clone();
        let mut exporter = Self::new(inputs, config)?;
        exporter.sequence = Some(sequence);
        Ok(exporter)
    }

    /// Resolves camera/calibration/timing and every implemented video option
    /// without writing output. Call off the application's UI thread.
    pub fn preflight_video(&self, options: &VideoExportOptions) -> Result<VideoPreflight> {
        self.preflight_video_with_cancel(options, &AtomicBool::new(false))
    }

    /// Cancellable preflight, including any sampling required for automatic optics.
    pub fn preflight_video_with_cancel(
        &self,
        options: &VideoExportOptions,
        cancel: &AtomicBool,
    ) -> Result<VideoPreflight> {
        if cancel.load(Ordering::Relaxed) {
            return Err(crate::Error::Cancelled);
        }
        let single;
        let sequence = match &self.sequence {
            Some(sequence) => sequence,
            None => {
                single = RecordingSequence::single(self.inputs.clone())?;
                &single
            }
        };
        pipeline_impl::preflight_video(sequence, &self.config, options, cancel)
    }

    /// Select the image directory before dispatching any work or backend retry.
    pub fn export_frames(
        &self,
        output_dir: impl AsRef<Path>,
        selection: FrameSelection,
        options: ImageExportOptions,
    ) -> ExportJob {
        let output_dir = output_dir.as_ref();
        match DirectoryPlan::new(output_dir) {
            Ok(destination) => self.export_frames_to(destination, selection, options),
            Err(error) => ExportJob::failed(crate::error::io_error(output_dir, error)),
        }
    }

    /// Use a still-image directory selected before input discovery.
    pub fn export_frames_to(
        &self,
        output_dir: DirectoryPlan,
        selection: FrameSelection,
        options: ImageExportOptions,
    ) -> ExportJob {
        let inputs = self.inputs.clone();
        let config = self.config.clone();
        let multiple_chapters = self
            .sequence
            .as_ref()
            .is_some_and(|sequence| sequence.chapters.len() > 1);
        spawn_export(move |context| {
            if multiple_chapters {
                return Err(crate::Error::MissingCapability("stitched still export currently accepts one chapter; use paired stream access for sequence fisheye images".into()));
            }
            let report =
                pipeline::export_frames(inputs, config, output_dir, selection, options, context)?;
            Ok(CompletedExport {
                report,
                video: None,
            })
        })
    }

    /// Select the movie parent at submission and keep the selection across retries.
    pub fn export_video(&self, output: impl AsRef<Path>, options: VideoExportOptions) -> ExportJob {
        match VideoDestination::new(output.as_ref()) {
            Ok(destination) => self.export_video_to(destination, options),
            Err(error) => ExportJob::failed(error),
        }
    }

    /// Use a destination selected before preflight or other application work.
    pub fn export_video_to(
        &self,
        output: VideoDestination,
        options: VideoExportOptions,
    ) -> ExportJob {
        let inputs = self.inputs.clone();
        let config = self.config.clone();
        let sequence = self.sequence.clone();
        spawn_export(move |context| {
            let sequence = sequence
                .map(Ok)
                .unwrap_or_else(|| RecordingSequence::single(inputs))?;
            let (report, video) =
                pipeline::export_video(sequence, config, output, options, context)?;
            Ok(CompletedExport {
                report,
                video: Some(video),
            })
        })
    }
}

// Return the movie through the worker result. No separate registration can
// fail after publication, and no shared slot survives a failed GPU attempt.
struct CompletedExport {
    report: ExportResult,
    video: Option<PublishedVideo>,
}

pub struct ExportJob {
    cancel: Arc<AtomicBool>,
    events: Receiver<ExportEvent>,
    worker: Option<JoinHandle<Result<CompletedExport>>>,
}

impl std::fmt::Debug for ExportJob {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ExportJob")
            .field("cancelled", &self.cancel.load(Ordering::Relaxed))
            .field("finished", &self.is_finished())
            .finish_non_exhaustive()
    }
}

impl ExportJob {
    /// Return a selection error through the same asynchronous job API.
    pub fn failed(error: crate::Error) -> Self {
        spawn_export(move |_| Err(error))
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub fn is_finished(&self) -> bool {
        self.worker.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub fn try_event(&self) -> Option<ExportEvent> {
        self.events.try_recv().ok()
    }

    pub fn recv_event_timeout(&self, timeout: Duration) -> Option<ExportEvent> {
        self.events.recv_timeout(timeout).ok()
    }

    /// Wait for a video job and retain the exact published file for a
    /// following decode stage. The reader was opened before publication and
    /// remains bound to that file even if the destination is replaced.
    pub fn wait_with_video(self) -> Result<(ExportResult, PublishedVideo)> {
        let result = self.join()?;
        let file = result
            .video
            .ok_or_else(|| crate::Error::Media("job did not publish a video".into()))?;
        Ok((result.report, file))
    }

    /// Wait for the export and return its completed report.
    pub fn wait(self) -> Result<ExportResult> {
        Ok(self.join()?.report)
    }

    fn join(mut self) -> Result<CompletedExport> {
        let worker = self.worker.take().ok_or_else(|| {
            crate::Error::Media("export worker result was already consumed".into())
        })?;
        worker
            .join()
            .map_err(|_| crate::Error::Media("export worker panicked".into()))?
    }
}

impl Drop for ExportJob {
    fn drop(&mut self) {
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
        {
            self.cancel();
        }
    }
}

#[derive(Clone)]
pub(crate) struct ExportContext {
    cancel: Arc<AtomicBool>,
    events: Sender<ExportEvent>,
    warnings: Arc<std::sync::Mutex<Vec<String>>>,
}

impl ExportContext {
    pub(crate) fn check_cancelled(&self) -> Result<()> {
        if self.cancel.load(Ordering::Acquire) {
            Err(crate::Error::Cancelled)
        } else {
            Ok(())
        }
    }

    pub(crate) fn emit(&self, event: ExportEvent) {
        if let ExportEvent::Warning(message) = &event {
            let mut warnings = self.warnings.lock().unwrap_or_else(|e| e.into_inner());
            if !warnings.contains(message) {
                warnings.push(message.clone());
            }
        }
        let _ = self.events.try_send(event);
    }

    fn warnings(&self) -> Vec<String> {
        self.warnings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

fn spawn_export(
    operation: impl FnOnce(ExportContext) -> Result<CompletedExport> + Send + 'static,
) -> ExportJob {
    const EVENT_CAPACITY: usize = 32;
    let cancel = Arc::new(AtomicBool::new(false));
    let (events_tx, events_rx) = crossbeam_channel::bounded(EVENT_CAPACITY);
    let context = ExportContext {
        cancel: Arc::clone(&cancel),
        events: events_tx,
        warnings: Default::default(),
    };
    let worker = std::thread::Builder::new()
        .name("insta360-export".into())
        .spawn(move || operation(context))
        .expect("failed to spawn insta360 export worker");

    ExportJob {
        cancel,
        events: events_rx,
        worker: Some(worker),
    }
}

pub(crate) fn temporary_output_path(output: &Path) -> PathBuf {
    let mut temporary = output.as_os_str().to_owned();
    temporary.push(".insta360-rs-part");
    PathBuf::from(temporary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temporary_output_is_a_sibling_with_a_distinct_name() {
        let output = Path::new("/tmp/panorama.mp4");
        assert_eq!(
            temporary_output_path(output),
            PathBuf::from("/tmp/panorama.mp4.insta360-rs-part")
        );
    }

    #[test]
    #[ignore = "requires the hydrated Git LFS recording corpus"]
    fn lfs_dropping_an_active_export_removes_its_published_images() {
        use crossbeam_channel::RecvTimeoutError;
        crate::recording_corpus::for_each_recording(|recording| {
            let directory = tempfile::tempdir().unwrap();
            let inputs = InputSet::discover(recording.path()).unwrap();
            let start = recording.sdk["movie"]["start_us"].as_u64().unwrap();
            let exporter = Exporter::new(
                inputs,
                StitchConfig {
                    backend: crate::ProcessingBackend::Cpu,
                    stabilization: crate::Stabilization::Off,
                    projection: Some(EquirectangularProjection {
                        width: 128,
                        height: 64,
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
            let job = exporter.export_frames(
                directory.path(),
                FrameSelection::Timestamps(
                    (start..start + 10_000).map(Duration::from_micros).collect(),
                ),
                ImageExportOptions::default(),
            );
            let events = job.events.clone();
            let cancelled = Arc::clone(&job.cancel);
            let timeout = Duration::from_secs(30);
            loop {
                let event = events
                    .recv_timeout(timeout)
                    .expect("waiting for a published image");
                if matches!(event, ExportEvent::Progress(progress) if progress.completed > 0) {
                    break;
                }
            }
            assert!(directory.path().read_dir().unwrap().next().is_some());
            drop(job);
            assert!(cancelled.load(Ordering::Acquire));
            // The worker owns the last sender until its export attempt unwinds.
            loop {
                match events.recv_timeout(timeout) {
                    Ok(_) => continue,
                    Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => panic!("dropped export did not finish"),
                }
            }
            assert!(directory.path().read_dir().unwrap().next().is_none());
        });
    }
}
