use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ffmpeg_next as ffmpeg;
use image::ImageEncoder;

use crate::calibration::OffsetSource;
use crate::color::CubeLut;
use crate::container::{InsvMetadata, RecordedColorMode};
use crate::{
    AudioPolicy, BackendReport, ColorConversion, CpuStitcher, EquirectangularProjection, Error,
    ExportResult, FrameSelection, GpuFailure, GpuFailureCode, GpuFailureStage, ImageExportOptions,
    ImageFormat, InputSet, LensFrame, MediaAcceleration, Orientation, PanoramaFrame,
    ProcessingBackend, ResolvedCalibration, Result, StitchConfig, VideoBitDepth,
    VideoExportOptions,
};

use super::destination::publication_error;
use super::stabilization::{FileStabilizer, MotionSelection};
use super::{
    temporary_output_path, DirectoryPlan, ExportContext, ExportEvent, ExportPhase, ExportProgress,
    MuxOutput, PublishedVideo, VideoDestination,
};
use crate::motion::FrameMotion;
use crate::staging::{OutputDirectory, Rollback, WritableFile};
use crate::stitch::{PreparedStitchPlan, StitchPlanner, StitchSource};
use crate::stream::{
    allocate_video_frame, convert_scaled_rgb, scale_video_frame, set_scaler_color, RgbScaler,
};

#[path = "accessory.rs"]
mod accessory;
pub use accessory::resolve_chapter_calibration;
#[path = "enhancements.rs"]
mod enhancements;
#[cfg(feature = "ai-stitching")]
pub use enhancements::StillColorPlus;
#[path = "render.rs"]
mod render;
pub use render::{
    inspect_frame_dimensions, FrameCalibrationInfo, FrameDimensions, FrameRenderInfo,
    FrameStitchPlan, NativeColorProcessor, RecordingFrameRenderer, RenderedFrame,
};

const VIDEO_TRACKS: usize = 2;
const RGB_CHANNELS: usize = 3;
const MAX_SELECTIONS: usize = 1_000_000;
const PROGRESS_FRAME_INTERVAL: u64 = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BackendAttempt {
    Cpu,
    Gpu,
}

fn backend_attempts(requested: ProcessingBackend) -> &'static [BackendAttempt] {
    const CPU: &[BackendAttempt] = &[BackendAttempt::Cpu];
    const GPU: &[BackendAttempt] = &[BackendAttempt::Gpu];
    const AUTO: &[BackendAttempt] = &[BackendAttempt::Gpu, BackendAttempt::Cpu];

    match requested {
        ProcessingBackend::Auto => AUTO,
        ProcessingBackend::Cpu => CPU,
        ProcessingBackend::Gpu => GPU,
    }
}

fn take_gpu_failure(error: Error) -> Result<GpuFailure> {
    match error {
        Error::GpuUnavailable(failure) | Error::GpuProcessing(failure) => Ok(*failure),
        error => Err(error),
    }
}

fn run_with_backend_fallback<T>(
    requested: ProcessingBackend,
    context: &ExportContext,
    operation: &str,
    mut run_attempt: impl FnMut(ProcessingBackend, ProcessingBackend, Option<GpuFailure>) -> Result<T>,
) -> Result<T> {
    if requested != ProcessingBackend::Auto {
        return run_attempt(requested, requested, None);
    }

    match run_attempt(ProcessingBackend::Gpu, ProcessingBackend::Auto, None) {
        Ok(result) => Ok(result),
        Err(error) => {
            let failure = take_gpu_failure(error)?;
            context.emit(ExportEvent::Warning(format!(
                "GPU stitching failed; restarting the complete {operation} on CPU: {failure}"
            )));
            run_attempt(
                ProcessingBackend::Cpu,
                ProcessingBackend::Auto,
                Some(failure),
            )
        }
    }
}

pub(super) fn export_frames(
    inputs: InputSet,
    config: StitchConfig,
    directory: DirectoryPlan,
    selection: FrameSelection,
    options: ImageExportOptions,
    context: ExportContext,
    started: Instant,
) -> Result<ExportResult> {
    let requested = config.backend;
    run_with_backend_fallback(
        requested,
        &context,
        "frame export",
        |selected, reported_request, fallback| {
            let mut attempt_config = config.clone();
            attempt_config.backend = selected;
            export_frames_attempt(
                inputs.clone(),
                attempt_config,
                &directory,
                &selection,
                options.clone(),
                context.clone(),
                started,
                reported_request,
                fallback,
            )
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn export_frames_attempt(
    inputs: InputSet,
    config: StitchConfig,
    directory: &DirectoryPlan,
    selection: &FrameSelection,
    options: ImageExportOptions,
    context: ExportContext,
    started: Instant,
    requested: ProcessingBackend,
    fallback: Option<GpuFailure>,
) -> Result<ExportResult> {
    context.check_cancelled()?;
    validate_frame_export_config(&inputs, &options)?;
    config.underwater_color.validate_capabilities()?;
    ffmpeg::init().map_err(|error| media_error("initializing FFmpeg", error))?;
    let sequence = crate::RecordingSequence::single(inputs.clone())?;
    let dimensions = inspect_frame_dimensions(&sequence)?[0];
    let width = options.scale_width.unwrap_or(
        dimensions
            .width
            .checked_mul(2)
            .ok_or_else(|| Error::InvalidMedia("default panorama width overflow".into()))?,
    );
    let projection = if options.scale_width.is_some() {
        EquirectangularProjection {
            width,
            height: width / 2,
        }
    } else {
        config.projection.unwrap_or(EquirectangularProjection {
            width,
            height: width / 2,
        })
    };
    let mut selection = SelectionPlan::new(selection)?;
    let start = selection.first_seek_timestamp();
    let mut reader = crate::PairedReader::open(&sequence, start)?;
    // The initial timestamp seek belongs to PairedReader::open. Further
    // jumps require matching native tables for both lenses, even for time
    // selections. Otherwise keep decoding the original pair stream.
    let samples = if sequence.supports_sparse_seeks()
        && (selection.kind == SelectionKind::Indices
            || selection.len() > 1
            || config.stabilization != crate::Stabilization::Off)
    {
        reader.ordinal_timestamps()?
    } else {
        None
    };
    let motion_range = samples
        .as_ref()
        .map_or(Ok(None), |samples| selection.resolve_times(samples));
    let mut renderer = RecordingFrameRenderer::for_attempt(
        sequence.clone(),
        config,
        requested,
        fallback,
        &context,
    )?;
    if let Ok(Some(selection)) = &motion_range {
        renderer.select_motion(*selection);
    }
    let prepared = renderer.prepare(0, projection, &context.cancel)?;
    renderer.emit_preparation(&context);
    context.emit(ExportEvent::BackendSelected(Box::new(
        renderer.report().clone(),
    )));
    let total = selection.len() as u64;

    let directory = directory
        .prepare()
        .map_err(|e| crate::error::io_error(directory.path(), e))?;

    // Selection errors historically leave an empty output directory after
    // successful media preparation, including for asynchronous callers.
    motion_range?;

    let extension = match options.format {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpg",
    };
    let mut outputs = Vec::with_capacity(selection.len());
    let mut created_outputs = Rollback::for_directory(&directory);
    let mut last_progress_frame = 0_u64;
    let mut synchronized_index = 0_u64;
    let mut previous_source_time = None;
    let mut seek_next = true;
    loop {
        if seek_next && samples.is_some() && selection.kind != SelectionKind::Indices {
            // A later independently decodable GOP can follow damaged pictures.
            // Preserve cached decoder state for selections within the same GOP.
            let seek = selection.targets[selection.next].time;
            reader.advance_to(seek, previous_source_time)?;
        }
        let Some(pair) = reader.next_pair(&context.cancel)? else {
            break;
        };
        previous_source_time = Some(pair.source_timestamp_micros);
        let timestamp = FrameTimestamp::Pts(pair.timestamp_micros);
        let media_time = duration_from_timestamp(timestamp);
        if synchronized_index.saturating_sub(last_progress_frame) >= PROGRESS_FRAME_INTERVAL {
            emit_progress(
                &context,
                ExportPhase::Decoding,
                outputs.len() as u64,
                total,
                media_time,
                started,
            );
            last_progress_frame = synchronized_index;
        }

        let index = if selection.kind == SelectionKind::IndexedTimestamps {
            samples
                .as_ref()
                .and_then(|track| track.index_of(pair.a_pts, pair.a_time_base))
                .ok_or_else(|| {
                    Error::InvalidMedia(
                        "decoded frame is absent from the source sample table".into(),
                    )
                })? as u64
        } else {
            synchronized_index
        };
        let requested = selection.take_matches(index, |time| reader.pair_before(&pair, time))?;
        synchronized_index = synchronized_index
            .checked_add(1)
            .ok_or_else(|| Error::InvalidMedia("decoded frame index overflow".into()))?;
        seek_next = !requested.is_empty();
        if requested.is_empty() {
            continue;
        }

        emit_progress(
            &context,
            ExportPhase::Stitching,
            outputs.len() as u64,
            total,
            media_time,
            started,
        );
        context.check_cancelled()?;
        let panorama = renderer
            .render_strict(&pair, projection, &context.cancel)?
            .frame;
        context.check_cancelled()?;

        for output_key in requested {
            emit_progress(
                &context,
                ExportPhase::Encoding,
                outputs.len() as u64,
                total,
                media_time,
                started,
            );
            let name = format!("frame_{output_key}.{extension}");
            write_image_atomically(
                &directory,
                OsStr::new(&name),
                &panorama,
                &options,
                &context,
                &mut created_outputs,
            )?;
            outputs.push(directory.path().join(name));
        }
        if selection.is_complete() {
            break;
        }
    }

    if !selection.is_complete() {
        return Err(Error::InvalidMedia(format!(
            "the recording ended before {} requested frame(s) could be selected",
            selection.remaining()
        )));
    }

    context.check_cancelled()?;
    emit_progress(
        &context,
        ExportPhase::Finalizing,
        outputs.len() as u64,
        total,
        None,
        started,
    );
    created_outputs.commit_with_checkpoints(
        || context.check_cancelled(),
        |e| crate::error::io_error(directory.path(), e),
    )?;
    Ok(ExportResult {
        warnings: context.warnings(),
        video_bit_depth: None,
        frames_written: outputs.len() as u64,
        outputs,
        elapsed: started.elapsed(),
        backend: renderer.report().clone(),
        optics: prepared.optics,
    })
}

#[path = "audio.rs"]
mod audio;
#[path = "sequence_export.rs"]
mod sequence_export;
#[path = "underwater_color.rs"]
mod underwater_color;
pub(super) use sequence_export::preflight_video;
pub use sequence_export::{inspect_video_bit_depth, inspect_video_bit_depth_with_cancel};

pub(super) fn export_video(
    inputs: crate::RecordingSequence,
    config: StitchConfig,
    output: VideoDestination,
    options: VideoExportOptions,
    context: ExportContext,
    started: Instant,
) -> Result<(ExportResult, PublishedVideo)> {
    sequence_export::export_video(inputs, config, output, options, context, started)
}

fn validate_frame_export_config(_inputs: &InputSet, options: &ImageExportOptions) -> Result<()> {
    if matches!(options.format, ImageFormat::Jpeg) && !(1..=100).contains(&options.quality) {
        return Err(Error::InvalidMedia(
            "JPEG quality must be between 1 and 100".into(),
        ));
    }
    if options
        .scale_width
        .is_some_and(|width| width == 0 || width % 2 != 0)
    {
        return Err(Error::InvalidMedia(
            "image export width must be a non-zero even number for 2:1 output".into(),
        ));
    }
    Ok(())
}

fn validate_video_export_config(
    _inputs: &InputSet,
    output: &Path,
    options: &VideoExportOptions,
) -> Result<()> {
    if !(1..=100).contains(&options.quality) {
        return Err(Error::InvalidMedia(
            "HEVC quality must be between 1 and 100".into(),
        ));
    }
    if output.exists() {
        return Err(Error::InvalidMedia(format!(
            "refusing to overwrite existing output {}",
            output.display()
        )));
    }
    if let Some(projection) = options.projection {
        projection.validate()?;
        if projection.width % 2 != 0 || projection.height % 2 != 0 {
            return Err(Error::InvalidMedia(
                "HEVC YUV420 output dimensions must be even".into(),
            ));
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VideoRangeDecision {
    Before,
    Include(FrameTimestamp),
    End,
}

struct VideoRange {
    start: Duration,
    end: Option<Duration>,
    first_included_timestamp: Option<i64>,
}

impl VideoRange {
    fn new(
        start: Option<Duration>,
        duration: Option<Duration>,
        source_duration: Option<Duration>,
    ) -> Result<Self> {
        let start = start.unwrap_or_default();
        if duration == Some(Duration::ZERO) {
            return Err(Error::InvalidMedia(
                "video export duration must be greater than zero".into(),
            ));
        }
        duration_to_i64_micros(start)?;
        let end = duration
            .map(|length| {
                start.checked_add(length).ok_or_else(|| {
                    Error::InvalidMedia("video export interval timestamp overflowed".into())
                })
            })
            .transpose()?;
        if let Some(end) = end {
            duration_to_i64_micros(end)?;
        }
        if let Some(source) = source_duration {
            if start >= source {
                return Err(Error::InvalidMedia(format!(
                    "video export start {:.6}s is outside the {:.6}s recording",
                    start.as_secs_f64(),
                    source.as_secs_f64()
                )));
            }
        }
        Ok(Self {
            start,
            end,
            first_included_timestamp: None,
        })
    }

    #[cfg(test)]
    fn seek_timestamp(&self) -> Option<i64> {
        (!self.start.is_zero()).then_some(self.start.as_micros() as i64)
    }

    fn effective_duration(&self, source_duration: Option<Duration>) -> Option<Duration> {
        let end = match (self.end, source_duration) {
            (Some(a), Some(b)) => a.min(b),
            (Some(t), None) | (None, Some(t)) => t,
            (None, None) => return None,
        };
        end.checked_sub(self.start)
    }

    fn classify(
        &mut self,
        timestamp: FrameTimestamp,
        before: impl Fn(Duration) -> bool,
    ) -> Result<VideoRangeDecision> {
        let FrameTimestamp::Pts(timestamp) = timestamp else {
            if !self.start.is_zero() || self.end.is_some() {
                return Err(Error::InvalidMedia(
                    "timestamp-bounded video export requires presentation timestamps on both tracks".into()));
            }
            return Ok(VideoRangeDecision::Include(timestamp));
        };
        if before(self.start) {
            return Ok(VideoRangeDecision::Before);
        }
        if self.end.is_some_and(|end| !before(end)) {
            return Ok(VideoRangeDecision::End);
        }
        let first = *self.first_included_timestamp.get_or_insert(timestamp);
        let rebased = timestamp.checked_sub(first).ok_or_else(|| {
            Error::InvalidMedia("rebased video timestamp overflowed unexpectedly".into())
        })?;
        Ok(VideoRangeDecision::Include(FrameTimestamp::Pts(rebased)))
    }
}

fn stitch_motion(
    stabilizer: Option<&FileStabilizer>,
    timestamp: FrameTimestamp,
) -> Result<FrameMotion> {
    let Some(stabilizer) = stabilizer else {
        return FrameMotion::global(Orientation::IDENTITY);
    };
    let FrameTimestamp::Pts(pts_micros) = timestamp else {
        return Err(Error::InvalidMedia(
            "stabilization requires presentation timestamps".into(),
        ));
    };
    stabilizer.frame_motion(pts_micros)
}

fn unsupported_hdr() -> Error {
    Error::MissingCapability("Stitched export supports SDR. Dolby, PQ and HLG input require a verified HDR tone mapper. Original encoded extraction remains available.".into())
}

fn validate_sdr_metadata(metadata: &InsvMetadata) -> Result<()> {
    if metadata.has_hdr_declaration() {
        Err(unsupported_hdr())
    } else {
        Ok(())
    }
}

fn validate_source_color(chapter: &crate::RecordingChapter) -> Result<()> {
    validate_sdr_metadata(&chapter.inspection.metadata)?;
    for index in 0..chapter.inputs.paths().len() {
        let input = chapter.inputs.open_media(index)?;
        for stream in input
            .streams()
            .filter(|stream| stream.parameters().medium() == ffmpeg::media::Type::Video)
        {
            let parameters = stream.parameters();
            // SAFETY: the stream owns these parameters throughout this borrow.
            let transfer = unsafe { (*parameters.as_ptr()).color_trc };
            validate_transfer(transfer.into())?;
        }
    }
    Ok(())
}

fn validate_transfer(transfer: ffmpeg::util::color::TransferCharacteristic) -> Result<()> {
    use ffmpeg::util::color::TransferCharacteristic::{ARIB_STD_B67, SMPTE2084};
    if matches!(transfer, SMPTE2084 | ARIB_STD_B67) {
        Err(unsupported_hdr())
    } else {
        Ok(())
    }
}

fn color_lut_id(
    metadata: &InsvMetadata,
    conversion: ColorConversion,
) -> Result<Option<&'static str>> {
    let mode = metadata.capture_color_mode();
    match conversion {
        ColorConversion::Preserve => return Ok(None),
        _ if mode.is_err() => {
            return Err(Error::InvalidMedia(
                "recording has malformed or conflicting capture color metadata; select Preserve to retain its encoding".into(),
            ));
        }
        ColorConversion::Auto if mode != Ok(Some(RecordedColorMode::ILog)) => return Ok(None),
        ColorConversion::ILogToRec709
            if matches!(
                mode,
                Ok(Some(RecordedColorMode::Standard | RecordedColorMode::Dolby))
            ) =>
        {
            return Err(Error::InvalidMedia(
                "I-Log conversion conflicts with the recording's explicit standard/Dolby color mode"
                    .into(),
            ));
        }
        _ => {}
    }

    let lut = metadata.ilog_rec709_lut().ok_or_else(|| {
        Error::MissingCapability("I-Log conversion requires a matching camera LUT".into())
    })?;
    Ok(Some(lut))
}

/// Checks capture color compatibility without loading or verifying LUT assets.
/// Set `require_sdr` for panoramas or enabled underwater restoration. A selected
/// I-Log LUT also requires SDR. Dolby metadata is rejected for these paths;
/// encoded PQ/HLG transfer and resource availability are checked at preparation.
pub fn validate_color_metadata(
    metadata: &InsvMetadata,
    conversion: ColorConversion,
    require_sdr: bool,
) -> Result<()> {
    let lut = color_lut_id(metadata, conversion)?;
    if require_sdr || lut.is_some() {
        validate_sdr_metadata(metadata)?;
    }
    Ok(())
}

fn resolve_color_lut(
    metadata: &InsvMetadata,
    conversion: ColorConversion,
) -> Result<Option<Arc<CubeLut>>> {
    color_lut_id(metadata, conversion)?
        .map(|id| CubeLut::load_bundled(id).map(Arc::new))
        .transpose()
}

/// One renderer for the complete lifetime of an export attempt.
///
/// Keeping conversion state in the session is important: decoded frames remain
/// in their original FFmpeg layout until the selected renderer consumes them.
/// A portable GPU session can therefore upload YUV planes directly without
/// changing the decoder or synchronizer again.
struct StitchSession {
    renderer: SessionRenderer,
    report: BackendReport,
    converters: [RgbFrameConverter; VIDEO_TRACKS],
    color_lut: Option<Arc<CubeLut>>,
    seam_mode: crate::SeamMode,
    planner: StitchPlanner,
    current_plan: Option<Arc<PreparedStitchPlan>>,
    retained_plan: Option<Arc<PreparedStitchPlan>>,
}

enum SessionRenderer {
    Cpu(CpuStitcher),
    #[cfg(feature = "gpu")]
    Gpu(Box<crate::gpu::GpuStitcher>),
}

enum StitchedVideoFrame {
    Rgb(PanoramaFrame),
    Rgb10(EquirectangularProjection, Vec<u8>),
    #[cfg(feature = "gpu")]
    Yuv420(crate::gpu::GpuYuv420Output),
}

impl StitchedVideoFrame {
    fn width(&self) -> u32 {
        match self {
            Self::Rgb(frame) => frame.width(),
            Self::Rgb10(projection, _) => projection.width,
            #[cfg(feature = "gpu")]
            Self::Yuv420(frame) => frame.width(),
        }
    }

    fn height(&self) -> u32 {
        match self {
            Self::Rgb(frame) => frame.height(),
            Self::Rgb10(projection, _) => projection.height,
            #[cfg(feature = "gpu")]
            Self::Yuv420(frame) => frame.height(),
        }
    }

    fn is_gpu_yuv420(&self) -> bool {
        #[cfg(feature = "gpu")]
        {
            matches!(self, Self::Yuv420(_))
        }
        #[cfg(not(feature = "gpu"))]
        {
            false
        }
    }
}

impl StitchSession {
    fn select(
        selected: ProcessingBackend,
        requested: ProcessingBackend,
        initial_fallback: Option<GpuFailure>,
        context: &ExportContext,
    ) -> Result<Self> {
        let mut fallback = initial_fallback;
        for &attempt in backend_attempts(selected) {
            match Self::try_open(attempt, requested, fallback.clone()) {
                Ok(session) => return Ok(session),
                Err(failure) if selected == ProcessingBackend::Auto => {
                    context.emit(ExportEvent::Warning(format!(
                        "GPU stitching is unavailable; using the CPU renderer: {failure}"
                    )));
                    fallback = Some(*failure);
                }
                Err(failure) => return Err(Error::GpuUnavailable(failure)),
            }
        }

        Err(Error::MissingCapability(
            "no stitch renderer was available for the requested backend".into(),
        ))
    }

    fn try_open(
        attempt: BackendAttempt,
        requested: ProcessingBackend,
        fallback: Option<GpuFailure>,
    ) -> std::result::Result<Self, Box<GpuFailure>> {
        match attempt {
            BackendAttempt::Cpu => {
                let report = match fallback {
                    Some(failure) => BackendReport::cpu_fallback(requested, failure),
                    None => BackendReport::cpu(requested),
                };
                let stitcher = CpuStitcher::new();
                let planner = StitchPlanner::with_masks(stitcher.mask_cache());
                Ok(Self {
                    renderer: SessionRenderer::Cpu(stitcher),
                    report,
                    converters: std::array::from_fn(|_| RgbFrameConverter::default()),
                    color_lut: None,
                    seam_mode: crate::SeamMode::Fixed,
                    planner,
                    current_plan: None,
                    retained_plan: None,
                })
            }
            BackendAttempt::Gpu => Self::open_gpu(requested),
        }
    }

    #[cfg(feature = "gpu")]
    fn open_gpu(requested: ProcessingBackend) -> std::result::Result<Self, Box<GpuFailure>> {
        let stitcher = crate::gpu::GpuStitcher::new().map_err(gpu_failure_from_error)?;
        Ok(Self::from_gpu(stitcher, requested))
    }

    #[cfg(feature = "gpu")]
    fn from_gpu(stitcher: crate::gpu::GpuStitcher, requested: ProcessingBackend) -> Self {
        let report = BackendReport::gpu(requested, stitcher.adapter_info().clone());
        let planner = StitchPlanner::with_masks(stitcher.mask_cache());
        Self {
            renderer: SessionRenderer::Gpu(Box::new(stitcher)),
            report,
            converters: std::array::from_fn(|_| RgbFrameConverter::default()),
            color_lut: None,
            seam_mode: crate::SeamMode::Fixed,
            planner,
            current_plan: None,
            retained_plan: None,
        }
    }

    #[cfg(not(feature = "gpu"))]
    fn open_gpu(_requested: ProcessingBackend) -> std::result::Result<Self, Box<GpuFailure>> {
        Err(gpu_session_unavailable())
    }

    fn retry_on_cpu(&mut self, failure: GpuFailure) {
        #[cfg(feature = "gpu")]
        if let SessionRenderer::Gpu(gpu) = &self.renderer {
            let mut cpu = CpuStitcher::with_masks(gpu.mask_cache());
            cpu.set_seam_blend(gpu.seam_blend);
            self.renderer = SessionRenderer::Cpu(cpu);
        }
        self.report = BackendReport::cpu_fallback(self.report.requested, failure);
    }

    fn set_color_lut(&mut self, lut: Option<Arc<CubeLut>>) {
        #[cfg(feature = "gpu")]
        if let SessionRenderer::Gpu(stitcher) = &mut self.renderer {
            stitcher.set_color_lut(lut.clone());
        }
        self.color_lut = lut;
    }

    fn configure_seam(&mut self, config: &StitchConfig) -> Result<()> {
        config.seam_mode.validate_capabilities()?;
        self.seam_mode = config.seam_mode;
        match &mut self.renderer {
            SessionRenderer::Cpu(cpu) => cpu.set_seam_blend(config.seam_blend),
            #[cfg(feature = "gpu")]
            SessionRenderer::Gpu(gpu) => gpu.set_seam_blend(config.seam_blend),
        }
        Ok(())
    }

    fn prepare_stitch_plan(
        &mut self,
        pair: &SynchronizedPair<'_>,
        calibration: &ResolvedCalibration,
        motion: &FrameMotion,
        cancel: &AtomicBool,
    ) -> Result<()> {
        if self.seam_mode == crate::SeamMode::Fixed {
            self.current_plan = None;
        } else if let Some(plan) = &self.retained_plan {
            self.current_plan = Some(Arc::clone(plan));
        } else {
            let sources = [
                pair.frames[0].stitch_source()?,
                pair.frames[1].stitch_source()?,
            ];
            self.current_plan = Some(if let [Some(first), Some(second)] = sources {
                self.planner.prepare_sources_controlled(
                    &[first, second],
                    calibration,
                    motion,
                    self.seam_mode,
                    cancel,
                )?
            } else {
                // Mixed native/RGB inputs need the same chroma-support repair
                // as rendering before the solver observes converted pixels.
                let lenses = convert_masked_rgb(
                    &mut self.converters,
                    &mut self.planner,
                    &pair.frames,
                    calibration,
                )?;
                self.planner.prepare_sources_controlled(
                    &[StitchSource::Rgb(&lenses[0]), StitchSource::Rgb(&lenses[1])],
                    calibration,
                    motion,
                    self.seam_mode,
                    cancel,
                )?
            });
        }
        Ok(())
    }

    fn stitch(
        &mut self,
        pair: SynchronizedPair<'_>,
        calibration: &ResolvedCalibration,
        projection: EquirectangularProjection,
        motion: &FrameMotion,
        cancel: &AtomicBool,
        #[allow(unused_mut)] mut color: Option<underwater_color::FrameRestoration<'_>>,
    ) -> Result<PanoramaFrame> {
        for frame in &pair.frames {
            validate_transfer(frame.format.color.transfer)?;
        }
        self.prepare_stitch_plan(&pair, calibration, motion, cancel)?;
        let panorama = match &self.renderer {
            SessionRenderer::Cpu(stitcher) => {
                let lenses = convert_masked_rgb(
                    &mut self.converters,
                    &mut self.planner,
                    &pair.frames,
                    calibration,
                )?;
                let panorama = stitcher.stitch_with_motion_and_plan(
                    &lenses,
                    calibration,
                    projection,
                    motion,
                    self.current_plan.as_deref(),
                )?;
                if let Some(lut) = &self.color_lut {
                    let mut rgb = panorama.into_rgb8();
                    lut.apply_rgb8(&mut rgb)?;
                    PanoramaFrame::new(projection.width, projection.height, rgb)?
                } else {
                    panorama
                }
            }
            #[cfg(feature = "gpu")]
            SessionRenderer::Gpu(stitcher) => {
                #[cfg(feature = "underwater-ai")]
                if let Some(restoration) = &mut color {
                    if let Some(mut frame) = restoration.gpu_frame(projection)? {
                        let output = stitch_decoded_gpu_output(
                            stitcher,
                            &mut self.converters,
                            pair,
                            calibration,
                            projection,
                            motion,
                            self.current_plan.as_deref(),
                            &mut self.planner,
                            crate::gpu::GpuOutputRequest {
                                kind: crate::gpu::GpuOutputKind::Rgb,
                                underwater: Some(&mut frame),
                            },
                        )?;
                        return match output {
                            StitchedVideoFrame::Rgb(frame) => Ok(frame),
                            _ => unreachable!("requested RGB output"),
                        };
                    }
                }
                stitch_decoded_gpu_planned(
                    stitcher,
                    &mut self.converters,
                    pair,
                    calibration,
                    projection,
                    motion,
                    self.current_plan.as_deref(),
                    &mut self.planner,
                )?
            }
        };
        render::check_cancel(cancel)?;
        match color {
            Some(restoration) => restoration.process(panorama),
            None => Ok(panorama),
        }
    }

    fn stitch_video_ten(
        &mut self,
        pair: SynchronizedPair<'_>,
        calibration: &ResolvedCalibration,
        projection: EquirectangularProjection,
        motion: &FrameMotion,
        cancel: &AtomicBool,
    ) -> Result<StitchedVideoFrame> {
        fn source<'a>(
            frame: &'a DecodedVideoFrame<'_>,
        ) -> Result<crate::stitch::Yuv42016Frame<'a>> {
            validate_transfer(frame.format.color.transfer)?;
            match frame.stitch_source()? {
                Some(StitchSource::Yuv42016(source)) if source.bit_depth == 10 => Ok(source),
                _ => Err(Error::MissingCapability(
                    "10-bit export requires native 10-bit YUV420 with supported color metadata on every frame".into(),
                )),
            }
        }
        let frames = [source(&pair.frames[0])?, source(&pair.frames[1])?];
        self.prepare_stitch_plan(&pair, calibration, motion, cancel)?;
        let bytes = match &self.renderer {
            SessionRenderer::Cpu(stitcher) => stitcher.stitch_rgb10(
                &frames.map(StitchSource::Yuv42016),
                calibration,
                projection,
                motion,
                self.current_plan.as_deref(),
                self.color_lut.as_deref(),
            )?,
            #[cfg(feature = "gpu")]
            SessionRenderer::Gpu(stitcher) => {
                use crate::gpu::{GpuOutputKind, GpuRenderedFrame, GpuSourceFrames};
                let GpuRenderedFrame::Rgb10(bytes) = stitcher.stitch_sources(
                    GpuSourceFrames::Yuv10(&frames),
                    calibration,
                    projection,
                    motion,
                    GpuOutputKind::Rgb10.into(),
                    self.current_plan.as_deref(),
                )?
                else {
                    unreachable!("requested ten-bit RGB output")
                };
                bytes
            }
        };
        Ok(StitchedVideoFrame::Rgb10(projection, bytes))
    }

    fn stitch_video(
        &mut self,
        pair: SynchronizedPair<'_>,
        calibration: &ResolvedCalibration,
        projection: EquirectangularProjection,
        motion: &FrameMotion,
        cancel: &AtomicBool,
        #[allow(unused_mut)] mut color: Option<underwater_color::FrameRestoration<'_>>,
    ) -> Result<StitchedVideoFrame> {
        for frame in &pair.frames {
            validate_transfer(frame.format.color.transfer)?;
        }
        if matches!(&self.renderer, SessionRenderer::Cpu(_)) {
            return self
                .stitch(pair, calibration, projection, motion, cancel, color)
                .map(StitchedVideoFrame::Rgb);
        }
        if color
            .as_ref()
            .is_some_and(underwater_color::FrameRestoration::enabled)
        {
            #[cfg(all(feature = "gpu", feature = "underwater-ai"))]
            if let Some(restoration) = &mut color {
                if let Some(mut frame) = restoration.gpu_frame(projection)? {
                    self.prepare_stitch_plan(&pair, calibration, motion, cancel)?;
                    let SessionRenderer::Gpu(stitcher) = &self.renderer else {
                        unreachable!("CPU handled above");
                    };
                    return stitch_decoded_gpu_output(
                        stitcher,
                        &mut self.converters,
                        pair,
                        calibration,
                        projection,
                        motion,
                        self.current_plan.as_deref(),
                        &mut self.planner,
                        crate::gpu::GpuOutputRequest {
                            kind: crate::gpu::GpuOutputKind::Yuv420,
                            underwater: Some(&mut frame),
                        },
                    );
                }
            }
            // Zero strength bypasses inference and preserves the RGB encoder path.
            return self
                .stitch(pair, calibration, projection, motion, cancel, color)
                .map(StitchedVideoFrame::Rgb);
        }
        self.prepare_stitch_plan(&pair, calibration, motion, cancel)?;
        match &self.renderer {
            SessionRenderer::Cpu(_) => unreachable!("CPU handled above"),
            #[cfg(feature = "gpu")]
            SessionRenderer::Gpu(stitcher) => stitch_decoded_gpu_video_planned(
                stitcher,
                &mut self.converters,
                pair,
                calibration,
                projection,
                motion,
                self.current_plan.as_deref(),
                &mut self.planner,
            ),
        }
    }

    fn recycle_video_frame(&self, frame: StitchedVideoFrame) {
        match (&self.renderer, frame) {
            #[cfg(feature = "gpu")]
            (SessionRenderer::Gpu(stitcher), StitchedVideoFrame::Yuv420(frame)) => {
                stitcher.recycle_yuv420_output(frame);
            }
            _ => {}
        }
    }
}

fn convert_masked_rgb(
    converters: &mut [RgbFrameConverter; VIDEO_TRACKS],
    planner: &mut StitchPlanner,
    frames: &[DecodedVideoFrame<'_>; VIDEO_TRACKS],
    calibration: &ResolvedCalibration,
) -> Result<[LensFrame; VIDEO_TRACKS]> {
    let mut lenses = [
        converters[0].convert(&frames[0])?,
        converters[1].convert(&frames[1])?,
    ];
    for (index, frame) in frames.iter().enumerate() {
        if let Some(source) = frame.stitch_source()? {
            planner.repair_rgb_support(&mut lenses[index], source, calibration, index)?;
        }
    }
    Ok(lenses)
}

#[cfg(all(feature = "gpu", test))]
fn stitch_decoded_gpu(
    stitcher: &crate::gpu::GpuStitcher,
    converters: &mut [RgbFrameConverter; VIDEO_TRACKS],
    pair: SynchronizedPair<'_>,
    calibration: &ResolvedCalibration,
    projection: EquirectangularProjection,
    motion: &FrameMotion,
) -> Result<PanoramaFrame> {
    stitch_decoded_gpu_planned(
        stitcher,
        converters,
        pair,
        calibration,
        projection,
        motion,
        None,
        &mut StitchPlanner::default(),
    )
}

#[cfg(feature = "gpu")]
#[allow(clippy::too_many_arguments)]
fn stitch_decoded_gpu_planned(
    stitcher: &crate::gpu::GpuStitcher,
    converters: &mut [RgbFrameConverter; VIDEO_TRACKS],
    pair: SynchronizedPair<'_>,
    calibration: &ResolvedCalibration,
    projection: EquirectangularProjection,
    motion: &FrameMotion,
    plan: Option<&PreparedStitchPlan>,
    planner: &mut StitchPlanner,
) -> Result<PanoramaFrame> {
    match stitch_decoded_gpu_output(
        stitcher,
        converters,
        pair,
        calibration,
        projection,
        motion,
        plan,
        planner,
        crate::gpu::GpuOutputKind::Rgb.into(),
    )? {
        StitchedVideoFrame::Rgb(frame) => Ok(frame),
        _ => unreachable!("requested RGB output"),
    }
}

#[cfg(all(feature = "gpu", test))]
fn stitch_decoded_gpu_video(
    stitcher: &crate::gpu::GpuStitcher,
    converters: &mut [RgbFrameConverter; VIDEO_TRACKS],
    pair: SynchronizedPair<'_>,
    calibration: &ResolvedCalibration,
    projection: EquirectangularProjection,
    motion: &FrameMotion,
) -> Result<StitchedVideoFrame> {
    stitch_decoded_gpu_video_planned(
        stitcher,
        converters,
        pair,
        calibration,
        projection,
        motion,
        None,
        &mut StitchPlanner::default(),
    )
}

#[cfg(feature = "gpu")]
#[allow(clippy::too_many_arguments)]
fn stitch_decoded_gpu_video_planned(
    stitcher: &crate::gpu::GpuStitcher,
    converters: &mut [RgbFrameConverter; VIDEO_TRACKS],
    pair: SynchronizedPair<'_>,
    calibration: &ResolvedCalibration,
    projection: EquirectangularProjection,
    motion: &FrameMotion,
    plan: Option<&PreparedStitchPlan>,
    planner: &mut StitchPlanner,
) -> Result<StitchedVideoFrame> {
    stitch_decoded_gpu_output(
        stitcher,
        converters,
        pair,
        calibration,
        projection,
        motion,
        plan,
        planner,
        crate::gpu::GpuOutputKind::Yuv420.into(),
    )
}

#[cfg(feature = "gpu")]
#[allow(clippy::too_many_arguments)]
fn stitch_decoded_gpu_output(
    stitcher: &crate::gpu::GpuStitcher,
    converters: &mut [RgbFrameConverter; VIDEO_TRACKS],
    pair: SynchronizedPair<'_>,
    calibration: &ResolvedCalibration,
    projection: EquirectangularProjection,
    motion: &FrameMotion,
    plan: Option<&PreparedStitchPlan>,
    planner: &mut StitchPlanner,
    mut output: crate::gpu::GpuOutputRequest<'_>,
) -> Result<StitchedVideoFrame> {
    use crate::gpu::{GpuOutputKind, GpuRenderedFrame, GpuSourceFrames};
    let [first, second] = pair.frames;
    let rendered = if let (Some(a), Some(b)) = (first.gpu_yuv420()?, second.gpu_yuv420()?) {
        stitcher.stitch_sources(
            GpuSourceFrames::Yuv420(&[a, b]),
            calibration,
            projection,
            motion,
            output,
            plan,
        )?
    } else if let (Some(a), Some(b)) = (first.gpu_nv12()?, second.gpu_nv12()?) {
        stitcher.stitch_sources(
            GpuSourceFrames::Nv12(&[a, b]),
            calibration,
            projection,
            motion,
            output,
            plan,
        )?
    } else {
        let lenses = convert_masked_rgb(converters, planner, &[first, second], calibration)?;
        // Preserve the existing RGB encoder path for converted/mixed source layouts.
        output.kind = GpuOutputKind::Rgb;
        stitcher.stitch_sources(
            GpuSourceFrames::Rgb(&lenses),
            calibration,
            projection,
            motion,
            output,
            plan,
        )?
    };
    Ok(match rendered {
        GpuRenderedFrame::Rgb(frame) => StitchedVideoFrame::Rgb(frame),
        GpuRenderedFrame::Rgb10(bytes) => StitchedVideoFrame::Rgb10(projection, bytes),
        GpuRenderedFrame::Yuv420(frame) => StitchedVideoFrame::Yuv420(frame),
    })
}

#[cfg(not(feature = "gpu"))]
fn gpu_session_unavailable() -> Box<GpuFailure> {
    Box::new(GpuFailure::new(
        GpuFailureCode::NotCompiled,
        GpuFailureStage::Discovery,
        "insta360-rs was built without the gpu feature",
    ))
}

#[cfg(feature = "gpu")]
fn gpu_failure_from_error(error: Error) -> Box<GpuFailure> {
    match error {
        Error::GpuUnavailable(failure) | Error::GpuProcessing(failure) => failure,
        error => Box::new(GpuFailure::new(
            GpuFailureCode::DeviceRequest,
            GpuFailureStage::Preparation,
            error.to_string(),
        )),
    }
}

#[derive(Default)]
struct RgbFrameConverter {
    scaler: Option<RgbScaler>,
}

impl RgbFrameConverter {
    fn convert(&mut self, decoded: &DecodedVideoFrame<'_>) -> Result<LensFrame> {
        self.convert_scaled(decoded, decoded.format.width, decoded.format.height)
    }

    fn convert_scaled(
        &mut self,
        decoded: &DecodedVideoFrame<'_>,
        width: u32,
        height: u32,
    ) -> Result<LensFrame> {
        decoded.validate_layout()?;
        let matrix = match decoded.format.color.matrix {
            ffmpeg::color::Space::Unspecified => ffmpeg::color::Space::BT709,
            space => space,
        };
        let rgb = convert_scaled_rgb(&mut self.scaler, &decoded.frame, width, height, matrix)?;
        LensFrame::new(width, height, rgb)
    }
}

fn rgb_to_yuv_scaler(width: u32, height: u32) -> Result<ffmpeg::software::scaling::Context> {
    rgb_scaler(
        width,
        height,
        ffmpeg::format::Pixel::RGB24,
        ffmpeg::format::Pixel::YUV420P,
    )
}

fn rgb_scaler(
    width: u32,
    height: u32,
    input: ffmpeg::format::Pixel,
    output: ffmpeg::format::Pixel,
) -> Result<ffmpeg::software::scaling::Context> {
    let mut scaler = ffmpeg::software::scaling::Context::get(
        input,
        width,
        height,
        output,
        width,
        height,
        ffmpeg::software::scaling::Flags::BILINEAR,
    )
    .map_err(|error| media_error("creating the HEVC color converter", error))?;
    // Match the GPU's direct YUV output, even when preserving the source curve.
    set_scaler_color(&mut scaler, ffmpeg::ffi::SWS_CS_ITU709, true, false)?;
    Ok(scaler)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameTimestamp {
    Pts(i64),
    // Only writer/selection unit tests construct a missing-timestamp value.
    #[allow(dead_code)]
    Sequence(u64),
}

struct SynchronizedPair<'a> {
    frames: [DecodedVideoFrame<'a>; VIDEO_TRACKS],
}

impl SynchronizedPair<'_> {
    fn source_dimensions(&self) -> Result<(u32, u32)> {
        let first = &self.frames[0].format;
        let second = &self.frames[1].format;
        if first.width != second.width || first.height != second.height {
            return Err(Error::InvalidMedia(format!(
                "dual video tracks have different decoded sizes: {}x{} and {}x{}",
                first.width, first.height, second.width, second.height
            )));
        }
        Ok((first.width, first.height))
    }
}

/// Plane and color description captured while the owning AVFrame is alive.
///
/// The renderer borrows each original plane without another decode or an
/// eager RGB conversion.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DecodedVideoFormat {
    pixel_format: ffmpeg::format::Pixel,
    width: u32,
    height: u32,
    planes: Vec<DecodedPlaneLayout>,
    color: VideoColorInfo,
}

impl DecodedVideoFormat {
    fn from_frame(frame: &ffmpeg::frame::Video) -> Self {
        let planes = (0..frame.planes())
            .map(|index| DecodedPlaneLayout {
                width: frame.plane_width(index),
                height: frame.plane_height(index),
                stride: frame.stride(index),
            })
            .collect();
        Self {
            pixel_format: frame.format(),
            width: frame.width(),
            height: frame.height(),
            planes,
            color: VideoColorInfo {
                range: frame.color_range(),
                matrix: frame.color_space(),
                primaries: frame.color_primaries(),
                transfer: frame.color_transfer_characteristic(),
                chroma_location: frame.chroma_location(),
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DecodedPlaneLayout {
    width: u32,
    height: u32,
    stride: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct VideoColorInfo {
    range: ffmpeg::util::color::Range,
    matrix: ffmpeg::util::color::Space,
    primaries: ffmpeg::util::color::Primaries,
    transfer: ffmpeg::util::color::TransferCharacteristic,
    chroma_location: ffmpeg::util::chroma::Location,
}

/// One format table for export planning and frame access. Entries give
/// component precision, least-significant padding, byte order and UV packing.
fn high_depth_yuv420_layout(format: ffmpeg::format::Pixel) -> Option<(u8, u8, bool, bool)> {
    use ffmpeg::format::Pixel;
    Some(match format {
        Pixel::P010LE => (10, 6, false, true),
        Pixel::P010BE => (10, 6, true, true),
        Pixel::YUV420P10LE => (10, 0, false, false),
        Pixel::YUV420P10BE => (10, 0, true, false),
        Pixel::YUV420P12LE => (12, 0, false, false),
        Pixel::YUV420P12BE => (12, 0, true, false),
        Pixel::YUV420P16LE => (16, 0, false, false),
        Pixel::YUV420P16BE => (16, 0, true, false),
        _ => return None,
    })
}

struct DecodedVideoFrame<'a> {
    // The AVFrame is ref-counted by FFmpeg. Keeping it here retains both
    // software plane buffers and any future native hardware-surface payload.
    frame: Cow<'a, ffmpeg::frame::Video>,
    format: DecodedVideoFormat,
}

impl<'a> DecodedVideoFrame<'a> {
    #[cfg(test)]
    fn new(frame: ffmpeg::frame::Video) -> Self {
        let format = DecodedVideoFormat::from_frame(&frame);
        Self {
            frame: Cow::Owned(frame),
            format,
        }
    }

    fn borrow(frame: &'a ffmpeg::frame::Video) -> Self {
        Self {
            frame: Cow::Borrowed(frame),
            format: DecodedVideoFormat::from_frame(frame),
        }
    }

    fn validate_layout(&self) -> Result<()> {
        let current = DecodedVideoFormat::from_frame(&self.frame);
        if current != self.format {
            return Err(Error::InvalidMedia(
                "decoded frame storage changed while it was queued".into(),
            ));
        }
        Ok(())
    }

    fn stitch_source(&self) -> Result<Option<StitchSource<'_>>> {
        if let Some(frame) = self.gpu_yuv420()? {
            return Ok(Some(StitchSource::Yuv420(frame)));
        }
        if let Some(frame) = self.gpu_nv12()? {
            return Ok(Some(StitchSource::Nv12(frame)));
        }
        use crate::stitch::{Plane, Yuv42016Frame};
        let Some((bit_depth, lsb_shift, big_endian, interleaved_chroma)) =
            high_depth_yuv420_layout(self.format.pixel_format)
        else {
            return Ok(None);
        };
        let required = if interleaved_chroma { 2 } else { 3 };
        if self.format.planes.len() < required {
            return Err(Error::InvalidMedia(
                "decoded high-bit-depth YUV420 frame has missing planes".into(),
            ));
        }
        let Some((range, matrix, chroma_location)) =
            self.format.color.yuv_metadata(self.format.pixel_format)
        else {
            return Ok(None);
        };
        let plane = |index: usize| Plane {
            data: self.frame.data(index),
            stride: self.format.planes[index].stride,
        };
        Ok(Some(StitchSource::Yuv42016(Yuv42016Frame {
            width: self.format.width,
            height: self.format.height,
            y: plane(0),
            u: plane(1),
            v: plane(if interleaved_chroma { 1 } else { 2 }),
            bit_depth,
            lsb_shift,
            big_endian,
            interleaved_chroma,
            range,
            matrix,
            chroma_location,
        })))
    }

    fn gpu_yuv420(&self) -> Result<Option<crate::stitch::Yuv420Frame<'_>>> {
        use crate::stitch::{Plane as GpuPlane, Yuv420Frame as GpuYuv420Frame};
        self.validate_layout()?;
        if !matches!(
            self.format.pixel_format,
            ffmpeg::format::Pixel::YUV420P | ffmpeg::format::Pixel::YUVJ420P
        ) {
            return Ok(None);
        }
        if self.format.planes.len() < 3 {
            return Err(Error::InvalidMedia(
                "decoded planar YUV420 frame has fewer than three planes".into(),
            ));
        }
        let Some((range, matrix, chroma_location)) =
            self.format.color.yuv_metadata(self.format.pixel_format)
        else {
            return Ok(None);
        };
        Ok(Some(GpuYuv420Frame {
            width: self.format.width,
            height: self.format.height,
            y: GpuPlane {
                data: self.frame.data(0),
                stride: self.format.planes[0].stride,
            },
            u: GpuPlane {
                data: self.frame.data(1),
                stride: self.format.planes[1].stride,
            },
            v: GpuPlane {
                data: self.frame.data(2),
                stride: self.format.planes[2].stride,
            },
            range,
            matrix,
            chroma_location,
        }))
    }

    fn gpu_nv12(&self) -> Result<Option<crate::stitch::Nv12Frame<'_>>> {
        use crate::stitch::{Nv12Frame as GpuNv12Frame, Plane as GpuPlane};
        self.validate_layout()?;
        // P010 and other high-bit-depth formats retain the established precision-
        // aware conversion fallback; they must never be interpreted as 8-bit NV12.
        if self.format.pixel_format != ffmpeg::format::Pixel::NV12 {
            return Ok(None);
        }
        if self.format.planes.len() < 2 {
            return Err(Error::InvalidMedia(
                "decoded NV12 frame has fewer than two planes".into(),
            ));
        }
        let Some((range, matrix, chroma_location)) =
            self.format.color.yuv_metadata(self.format.pixel_format)
        else {
            return Ok(None);
        };
        Ok(Some(GpuNv12Frame {
            width: self.format.width,
            height: self.format.height,
            y: GpuPlane {
                data: self.frame.data(0),
                stride: self.format.planes[0].stride,
            },
            uv: GpuPlane {
                data: self.frame.data(1),
                stride: self.format.planes[1].stride,
            },
            range,
            matrix,
            chroma_location,
        }))
    }
}

impl VideoColorInfo {
    fn yuv_metadata(
        self,
        pixel_format: ffmpeg::format::Pixel,
    ) -> Option<(
        crate::stitch::YuvRange,
        crate::stitch::YuvMatrix,
        crate::stitch::ChromaLocation,
    )> {
        use crate::stitch::{
            ChromaLocation as GpuChromaLocation, YuvMatrix as GpuYuvMatrix, YuvRange as GpuYuvRange,
        };
        let is_full_range_format = pixel_format == ffmpeg::format::Pixel::YUVJ420P;
        let range = match self.range {
            ffmpeg::util::color::Range::JPEG => GpuYuvRange::Full,
            ffmpeg::util::color::Range::MPEG => GpuYuvRange::Limited,
            ffmpeg::util::color::Range::Unspecified if is_full_range_format => GpuYuvRange::Full,
            ffmpeg::util::color::Range::Unspecified => GpuYuvRange::Limited,
        };
        let matrix = match self.matrix {
            ffmpeg::util::color::Space::BT709 | ffmpeg::util::color::Space::Unspecified => {
                GpuYuvMatrix::Bt709
            }
            ffmpeg::util::color::Space::BT470BG | ffmpeg::util::color::Space::SMPTE170M => {
                GpuYuvMatrix::Bt601
            }
            ffmpeg::util::color::Space::BT2020NCL => GpuYuvMatrix::Bt2020,
            _ => return None,
        };
        let chroma_location = match self.chroma_location {
            ffmpeg::util::chroma::Location::Center => GpuChromaLocation::Center,
            ffmpeg::util::chroma::Location::Left => GpuChromaLocation::Left,
            ffmpeg::util::chroma::Location::Unspecified if is_full_range_format => {
                GpuChromaLocation::Center
            }
            ffmpeg::util::chroma::Location::Unspecified => GpuChromaLocation::Left,
            _ => return None,
        };
        Some((range, matrix, chroma_location))
    }
}

fn native_pair(pair: &crate::FramePair) -> SynchronizedPair<'_> {
    SynchronizedPair {
        frames: [
            DecodedVideoFrame::borrow(&pair.a),
            DecodedVideoFrame::borrow(&pair.b),
        ],
    }
}

fn video_projection(
    config: &StitchConfig,
    options: &VideoExportOptions,
    pair: &SynchronizedPair<'_>,
) -> Result<EquirectangularProjection> {
    let (source_width, _) = pair.source_dimensions()?;
    let projection = options
        .projection
        .or(config.projection)
        .unwrap_or(EquirectangularProjection {
            width: source_width
                .checked_mul(2)
                .ok_or_else(|| Error::InvalidMedia("default panorama width overflowed".into()))?,
            height: source_width,
        })
        .validate()?;
    if projection.width % 2 != 0 || projection.height % 2 != 0 {
        return Err(Error::InvalidMedia(
            "HEVC YUV420 output dimensions must be even".into(),
        ));
    }
    Ok(projection)
}

struct HevcWriter {
    output: MuxOutput,
    encoder: ffmpeg::encoder::Video,
    scaler: Option<ffmpeg::software::scaling::Context>,
    width: u32,
    height: u32,
    stream_index: usize,
    time_base: ffmpeg::Rational,
    frame_rate: f64,
    final_name: OsString,
    rec709_output: bool,
    is_x265: bool,
    frames_submitted: u64,
    flushing: bool,
    audio_layout: Option<audio::AudioLayout>,
    audio_indices: Vec<usize>,
    audio_last_dts: Vec<Option<i64>>,
    encoder_report: super::EncoderReport,
}

#[derive(Clone, Copy)]
struct HevcEncodingPolicy {
    acceleration: MediaAcceleration,
    // Auto reaches the writer only for native RGB10. Try all Main 10
    // encoders before dropping precision on the last conversion.
    bit_depth: VideoBitDepth,
    direct_bt709_yuv: bool,
    converted_rec709: bool,
}

fn main10_format(codec: ffmpeg::Codec) -> Option<ffmpeg::format::Pixel> {
    use ffmpeg::format::Pixel;
    codec
        .video()
        .ok()?
        .formats()?
        .find(|pixel| matches!(pixel, Pixel::YUV420P10LE | Pixel::P010LE))
}

impl HevcWriter {
    #[cfg(test)]
    fn new(
        final_path: &Path,
        width: u32,
        height: u32,
        frame_rate: f64,
        quality: u8,
        policy: HevcEncodingPolicy,
    ) -> Result<Self> {
        Self::new_with_audio(
            &VideoDestination::new(final_path)?,
            width,
            height,
            frame_rate,
            quality,
            policy,
            None,
        )
    }

    fn new_with_audio(
        destination: &VideoDestination,
        width: u32,
        height: u32,
        frame_rate: f64,
        quality: u8,
        policy: HevcEncodingPolicy,
        audio_layout: Option<audio::AudioLayout>,
    ) -> Result<Self> {
        let candidates = hevc_encoder_candidates(policy.acceleration);
        if candidates.is_empty() {
            return Err(Error::MissingCapability(match policy.acceleration {
                MediaAcceleration::Hardware => {
                    "the FFmpeg runtime provides no hardware HEVC encoder".into()
                }
                MediaAcceleration::Software => {
                    "the FFmpeg runtime provides no software HEVC encoder".into()
                }
                MediaAcceleration::Auto => {
                    "the FFmpeg runtime provides no usable HEVC encoder".into()
                }
            }));
        }

        let directory = destination
            .directory()
            .prepare()
            .map_err(|e| crate::error::io_error(destination.directory().path(), e))?;
        let file = create_output(&directory, destination.name())?;
        // A stream keeps filesystem names such as "file:clip.mp4" out of the URL parser.
        let mut output = MuxOutput::new(file, "mp4")
            .map_err(|error| media_error("creating the MP4 muxer", error))?;
        let global_header = output
            .format()
            .flags()
            .contains(ffmpeg::format::Flags::GLOBAL_HEADER);
        let time_base = ffmpeg::util::mathematics::rescale::TIME_BASE;
        let rate = ffmpeg::Rational::from(frame_rate);

        let mut failures = Vec::new();
        let depths: &[VideoBitDepth] = match policy.bit_depth {
            VideoBitDepth::Auto => &[VideoBitDepth::Ten, VideoBitDepth::Eight],
            VideoBitDepth::Ten => &[VideoBitDepth::Ten],
            VideoBitDepth::Eight => &[VideoBitDepth::Eight],
        };
        let (codec, encoder) = depths
            .iter()
            .flat_map(|depth| {
                candidates.iter().filter_map(move |&codec| {
                    let pixel = if *depth == VideoBitDepth::Ten {
                        main10_format(codec)?
                    } else {
                        ffmpeg::format::Pixel::YUV420P
                    };
                    Some((codec, pixel))
                })
            })
            .find_map(|(codec, pixel)| {
                Self::open_encoder(
                    codec,
                    width,
                    height,
                    frame_rate,
                    quality,
                    global_header,
                    time_base,
                    rate,
                    policy,
                    pixel,
                )
                .inspect_err(|error| failures.push(format!("{}: {error}", codec.name())))
                .ok()
            })
            .ok_or_else(|| {
                Error::Media(format!(
                    "opening every eligible HEVC encoder failed: {}",
                    failures.join("; ")
                ))
            })?;

        let stream_index = {
            let mut stream = output
                .add_stream(codec)
                .map_err(|error| media_error("adding the HEVC MP4 stream", error))?;
            let stream_index = stream.index();
            stream.set_time_base(time_base);
            stream.set_rate(rate);
            stream.set_avg_frame_rate(rate);
            stream.set_parameters(&encoder);
            // The MP4 encoder uses global parameter sets. Declare this sample
            // entry for AVFoundation; keep copied source streams untouched.
            // SAFETY: output owns this new stream and its live codec parameters.
            unsafe {
                (*(*stream.as_mut_ptr()).codecpar).codec_tag = u32::from_le_bytes(*b"hvc1");
            }
            stream_index
        };
        let audio_indices = audio_layout
            .as_ref()
            .map(|layout| layout.add_output_streams(&mut output))
            .transpose()?
            .unwrap_or_default();
        // MP4 edit lists express track offsets in the movie time base. Match
        // the video clock so the default millisecond scale does not round away
        // the copied audio's sub-millisecond delay after a cut.
        let mut muxer_options = ffmpeg::Dictionary::new();
        muxer_options.set("movie_timescale", &time_base.denominator().to_string());
        output
            .write_header_with(muxer_options)
            .map_err(|error| media_error("writing the MP4 header", error))?;
        let bit_depth = match encoder.format() {
            ffmpeg::format::Pixel::YUV420P10LE | ffmpeg::format::Pixel::P010LE => {
                VideoBitDepth::Ten
            }
            _ => VideoBitDepth::Eight,
        };
        let scaler = if policy.direct_bt709_yuv {
            None
        } else if policy.bit_depth != VideoBitDepth::Eight {
            Some(rgb_scaler(
                width,
                height,
                ffmpeg::format::Pixel::X2RGB10LE,
                encoder.format(),
            )?)
        } else {
            Some(rgb_to_yuv_scaler(width, height)?)
        };
        Ok(Self {
            output,
            encoder,
            scaler,
            width,
            height,
            stream_index,
            time_base,
            frame_rate,
            final_name: destination.name().to_owned(),
            rec709_output: policy.converted_rec709,
            is_x265: codec.name() == "libx265",
            frames_submitted: 0,
            flushing: false,
            audio_last_dts: vec![None; audio_indices.len()],
            encoder_report: super::EncoderReport {
                bit_depth,
                name: codec.name().to_owned(),
                hardware: !matches!(codec.name(), "libx265" | "libkvazaar"),
                audio_tracks: audio_indices.len(),
            },
            audio_layout,
            audio_indices,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn open_encoder(
        codec: ffmpeg::Codec,
        width: u32,
        height: u32,
        frame_rate: f64,
        quality: u8,
        global_header: bool,
        time_base: ffmpeg::Rational,
        rate: ffmpeg::Rational,
        policy: HevcEncodingPolicy,
        pixel: ffmpeg::format::Pixel,
    ) -> Result<(ffmpeg::Codec, ffmpeg::encoder::Video)> {
        let mut encoder = ffmpeg::codec::context::Context::new_with_codec(codec)
            .encoder()
            .video()
            .map_err(|error| media_error("creating the HEVC encoder", error))?;
        encoder.set_width(width);
        encoder.set_height(height);
        encoder.set_format(pixel);
        // Both RGB conversion and direct GPU YUV produce limited-range samples,
        // independently of whether the source transfer curve was converted.
        encoder.set_color_range(ffmpeg::util::color::Range::MPEG);
        encoder.set_time_base(time_base);
        encoder.set_frame_rate(Some(rate));
        encoder.set_gop((frame_rate * 2.0).round().clamp(1.0, u32::MAX as f64) as u32);
        encoder.set_colorspace(ffmpeg::util::color::Space::BT709);
        // The YUV matrix does not establish the RGB transfer curve or gamut.
        // In particular, preserved I-Log must not be tagged as converted Rec.709.
        if policy.converted_rec709 {
            encoder.set_color_primaries(ffmpeg::util::color::Primaries::BT709);
            encoder.set_color_transfer_characteristic(
                ffmpeg::util::color::TransferCharacteristic::BT709,
            );
        }
        if global_header {
            encoder.set_flags(ffmpeg::codec::Flags::GLOBAL_HEADER);
        }

        let encoder = if codec.name() == "libx265" {
            let mut settings = ffmpeg::Dictionary::new();
            settings.set("preset", "medium");
            let crf = (40.0 - f64::from(quality) * 0.28).round().clamp(12.0, 40.0);
            settings.set("crf", &format!("{crf:.0}"));
            encoder
                .open_as_with(codec, settings)
                .map_err(|error| media_error("opening libx265", error))?
        } else {
            encoder.set_bit_rate(quality_target_bitrate(width, height, frame_rate, quality));
            encoder
                .open_as(codec)
                .map_err(|error| media_error("opening the HEVC encoder", error))?
        };
        if encoder.format() != pixel {
            return Err(Error::MissingCapability(
                "HEVC encoder changed the requested pixel format".into(),
            ));
        }
        Ok((codec, encoder))
    }
}

fn quality_target_bitrate(width: u32, height: u32, frame_rate: f64, quality: u8) -> usize {
    const REFERENCE_PIXELS: f64 = 1920.0 * 960.0;
    const SPATIAL_SCALING_EXPONENT: f64 = 0.62;

    let frame_pixels = f64::from(width) * f64::from(height);
    let spatial_scale = (frame_pixels / REFERENCE_PIXELS).powf(SPATIAL_SCALING_EXPONENT);
    let normalized_quality = f64::from(quality) / 100.0;
    // Hardware encoders generally expose bitrate rather than a portable CRF.
    // Weight the upper end heavily: photogrammetry presets must retain texture,
    // while low quality values should still produce genuinely compact files.
    // Resolution scales sublinearly because larger frames compress more
    // efficiently; linear bits-per-pixel scaling badly overshoots at 5.7K/8K.
    let bits_per_pixel = 0.02 + normalized_quality.powi(4) * 1.2;
    (REFERENCE_PIXELS * frame_rate * spatial_scale * bits_per_pixel)
        .round()
        .clamp(100_000.0, usize::MAX as f64) as usize
}

const HARDWARE_HEVC_ENCODERS: &[&str] = &[
    "hevc_videotoolbox",
    "hevc_mf",
    "hevc_nvenc",
    "hevc_amf",
    "hevc_vaapi",
];
const SOFTWARE_HEVC_ENCODERS: &[&str] = &["libx265", "libkvazaar"];

fn hevc_encoder_priority(acceleration: MediaAcceleration) -> Vec<&'static str> {
    match acceleration {
        MediaAcceleration::Hardware => HARDWARE_HEVC_ENCODERS.to_vec(),
        MediaAcceleration::Software => SOFTWARE_HEVC_ENCODERS.to_vec(),
        MediaAcceleration::Auto => HARDWARE_HEVC_ENCODERS
            .iter()
            .chain(SOFTWARE_HEVC_ENCODERS)
            .copied()
            .collect(),
    }
}

fn hevc_encoder_candidates(acceleration: MediaAcceleration) -> Vec<ffmpeg::Codec> {
    let mut candidates = hevc_encoder_priority(acceleration)
        .into_iter()
        .filter_map(ffmpeg::encoder::find_by_name)
        .collect::<Vec<_>>();
    if acceleration == MediaAcceleration::Auto {
        if let Some(codec) = ffmpeg::encoder::find(ffmpeg::codec::Id::HEVC) {
            if candidates
                .iter()
                .all(|candidate| candidate.name() != codec.name())
            {
                candidates.push(codec);
            }
        }
    }
    candidates
}

impl HevcWriter {
    fn write_audio(
        &mut self,
        chapter_index: usize,
        mut packet: ffmpeg::Packet,
        origin_micros: i64,
        end: Duration,
    ) -> Result<()> {
        let Some(layout) = &self.audio_layout else {
            return Ok(());
        };
        let chapter = layout.chapters.get(chapter_index).ok_or_else(|| {
            Error::InvalidMedia("audio packet refers to an unknown chapter".into())
        })?;
        let track_index = chapter
            .tracks
            .iter()
            .position(|track| track.source_index == packet.stream())
            .ok_or_else(|| Error::InvalidMedia("audio packet refers to an unknown track".into()))?;
        let output_index = self.audio_indices[track_index];
        let output = &mut self.output;
        let time_base = output
            .stream(output_index)
            .expect("created audio stream")
            .time_base();
        if !audio::prepare_packet(
            chapter,
            &mut packet,
            time_base,
            output_index,
            origin_micros,
            end,
        )? {
            return Ok(());
        }
        let dts = packet.dts().expect("validated audio DTS");
        if self.audio_last_dts[track_index].is_some_and(|previous| previous >= dts) {
            return Err(Error::InvalidMedia(
                "audio timestamps overlap or move backwards across chapters".into(),
            ));
        }
        self.audio_last_dts[track_index] = Some(dts);
        packet
            .write_interleaved(output)
            .map_err(|error| media_error("muxing original audio", error))
    }

    fn write(
        &mut self,
        panorama: &PanoramaFrame,
        timestamp: FrameTimestamp,
        frame_index: u64,
    ) -> Result<()> {
        self.write_rgb(
            panorama.width(),
            panorama.height(),
            panorama.as_rgb8(),
            timestamp,
            frame_index,
        )
    }

    fn write_rgb(
        &mut self,
        width: u32,
        height: u32,
        pixels: &[u8],
        timestamp: FrameTimestamp,
        frame_index: u64,
    ) -> Result<()> {
        if width != self.width || height != self.height {
            return Err(Error::InvalidMedia(
                "stitched video frame dimensions changed during export".into(),
            ));
        }
        let scaler = self.scaler.as_mut().ok_or_else(|| {
            Error::InvalidMedia("RGB frame sent to a direct-YUV HEVC writer".into())
        })?;
        let format = scaler.input().format;
        let mut rgb = allocate_video_frame(format, width, height)?;
        copy_rgb_into_frame(pixels, &mut rgb)?;
        let mut yuv = allocate_video_frame(self.encoder.format(), width, height)?;
        scale_video_frame(scaler, &rgb, &mut yuv)?;
        yuv.set_color_range(ffmpeg::util::color::Range::MPEG);
        yuv.set_color_space(ffmpeg::util::color::Space::BT709);
        if self.rec709_output {
            yuv.set_color_primaries(ffmpeg::util::color::Primaries::BT709);
            yuv.set_color_transfer_characteristic(
                ffmpeg::util::color::TransferCharacteristic::BT709,
            );
        }
        let pts = match timestamp {
            FrameTimestamp::Pts(value) => value,
            FrameTimestamp::Sequence(_) => {
                ((frame_index as f64 / self.frame_rate) * 1_000_000.0).round() as i64
            }
        };
        yuv.set_pts(Some(pts));
        self.encoder
            .send_frame(&yuv)
            .map_err(|error| media_error("sending a frame to the HEVC encoder", error))?;
        self.frames_submitted += 1;
        self.drain_packets()
    }

    fn write_stitched(
        &mut self,
        frame: &StitchedVideoFrame,
        timestamp: FrameTimestamp,
        frame_index: u64,
    ) -> Result<()> {
        match frame {
            StitchedVideoFrame::Rgb(panorama) => self.write(panorama, timestamp, frame_index),
            StitchedVideoFrame::Rgb10(projection, bytes) => self.write_rgb(
                projection.width,
                projection.height,
                bytes,
                timestamp,
                frame_index,
            ),
            #[cfg(feature = "gpu")]
            StitchedVideoFrame::Yuv420(yuv) => self.write_yuv420(yuv, timestamp, frame_index),
        }
    }

    #[cfg(feature = "gpu")]
    fn write_yuv420(
        &mut self,
        source: &crate::gpu::GpuYuv420Output,
        timestamp: FrameTimestamp,
        frame_index: u64,
    ) -> Result<()> {
        if source.width() != self.width || source.height() != self.height {
            return Err(Error::InvalidMedia(
                "stitched GPU video frame dimensions changed during export".into(),
            ));
        }
        let mut yuv = allocate_video_frame(
            ffmpeg::format::Pixel::YUV420P,
            source.width(),
            source.height(),
        )?;
        yuv.set_color_range(ffmpeg::util::color::Range::MPEG);
        yuv.set_color_space(ffmpeg::util::color::Space::BT709);
        if self.rec709_output {
            yuv.set_color_primaries(ffmpeg::util::color::Primaries::BT709);
            yuv.set_color_transfer_characteristic(
                ffmpeg::util::color::TransferCharacteristic::BT709,
            );
        }
        let source_planes = source.planes();
        let widths = [source.width(), source.width() / 2, source.width() / 2];
        let heights = [source.height(), source.height() / 2, source.height() / 2];
        for plane_index in 0..3 {
            let row_len = widths[plane_index] as usize;
            let rows = heights[plane_index] as usize;
            let destination_stride = yuv.stride(plane_index);
            if destination_stride < row_len || source_planes[plane_index].stride < row_len {
                return Err(Error::InvalidMedia(
                    "YUV420 plane stride is smaller than its visible row".into(),
                ));
            }
            for row in 0..rows {
                let source_start = row * source_planes[plane_index].stride;
                let destination_start = row * destination_stride;
                yuv.data_mut(plane_index)[destination_start..destination_start + row_len]
                    .copy_from_slice(
                        &source_planes[plane_index].data[source_start..source_start + row_len],
                    );
            }
        }
        let pts = match timestamp {
            FrameTimestamp::Pts(value) => value,
            FrameTimestamp::Sequence(_) => {
                ((frame_index as f64 / self.frame_rate) * 1_000_000.0).round() as i64
            }
        };
        yuv.set_pts(Some(pts));
        self.encoder
            .send_frame(&yuv)
            .map_err(|error| media_error("sending a GPU YUV frame to the HEVC encoder", error))?;
        self.frames_submitted += 1;
        self.drain_packets()
    }

    fn drain_packets(&mut self) -> Result<()> {
        loop {
            let mut packet = ffmpeg::Packet::empty();
            match self.encoder.receive_packet(&mut packet) {
                Ok(()) => {}
                Err(ffmpeg::Error::Other { errno })
                    if errno == ffmpeg::ffi::EAGAIN && !self.flushing =>
                {
                    break
                }
                Err(ffmpeg::Error::Eof) if self.flushing => break,
                Err(error) => return Err(media_error("receiving an HEVC packet", error)),
            }
            let output = &mut self.output;
            let output_time_base = output
                .stream(self.stream_index)
                .expect("created stream remains present")
                .time_base();
            packet.set_stream(self.stream_index);
            if self.is_x265 && self.flushing && self.frames_submitted < 3 {
                // x265 initializes m_bframeDelayTime on the third input with
                // its default B-pyramid. Flushing only one or two frames can
                // otherwise return uninitialized DTS (encoder.cpp, Encoder::encode).
                // These clips cannot contain reordered B-frames, so decode
                // and presentation order coincide. Keep normal encoder DTS
                // for every longer clip and every other encoder.
                packet.set_dts(packet.pts());
            }
            packet.rescale_ts(self.time_base, output_time_base);
            packet
                .write_interleaved(output)
                .map_err(|error| media_error("muxing an HEVC packet", error))?;
        }
        Ok(())
    }

    fn finish(mut self, context: &ExportContext) -> Result<PublishedVideo> {
        context.check_cancelled()?;
        self.encoder
            .send_eof()
            .map_err(|error| media_error("flushing the HEVC encoder", error))?;
        self.flushing = true;
        self.drain_packets()?;
        let temporary = self.output.finish()?;
        context.check_cancelled()?;
        PublishedVideo::publish(temporary, &self.final_name)
    }
}

fn copy_rgb_into_frame(rgb: &[u8], frame: &mut ffmpeg::frame::Video) -> Result<()> {
    let bytes_per_pixel = if frame.format() == ffmpeg::format::Pixel::X2RGB10LE {
        4
    } else {
        RGB_CHANNELS
    };
    let row_len = usize::try_from(frame.width())
        .ok()
        .and_then(|width| width.checked_mul(bytes_per_pixel))
        .ok_or_else(|| Error::InvalidMedia("RGB row size overflowed".into()))?;
    let height = frame.height() as usize;
    let expected = row_len
        .checked_mul(height)
        .ok_or_else(|| Error::InvalidMedia("RGB frame size overflowed".into()))?;
    if rgb.len() != expected {
        return Err(Error::InvalidMedia(format!(
            "stitched RGB frame has {} bytes, expected {expected}",
            rgb.len()
        )));
    }
    let stride = frame.stride(0);
    if stride < row_len {
        return Err(Error::InvalidMedia(
            "FFmpeg allocated an undersized RGB row".into(),
        ));
    }
    for row in 0..height {
        let source_start = row * row_len;
        let destination_start = row * stride;
        frame.data_mut(0)[destination_start..destination_start + row_len]
            .copy_from_slice(&rgb[source_start..source_start + row_len]);
    }
    Ok(())
}

fn write_image_atomically(
    directory: &OutputDirectory,
    name: &OsStr,
    panorama: &crate::PanoramaFrame,
    options: &ImageExportOptions,
    context: &ExportContext,
    created: &mut Rollback,
) -> Result<()> {
    context.check_cancelled()?;
    let output = directory.path().join(name);
    if output.exists() {
        return Err(Error::InvalidMedia(format!(
            "refusing to overwrite existing output {}",
            output.display()
        )));
    }
    let temporary = temporary_output_path(Path::new(name));
    let mut file = WritableFile::checked_content(directory, temporary.as_os_str())
        .map_err(|e| crate::error::io_error(directory.path().join(temporary), e))?;
    let mut writer = BufWriter::new(&mut file);
    match options.format {
        ImageFormat::Png => image::codecs::png::PngEncoder::new(&mut writer)
            .write_image(
                panorama.as_rgb8(),
                panorama.width(),
                panorama.height(),
                image::ExtendedColorType::Rgb8,
            )
            .map_err(|error| Error::Media(format!("encoding PNG output failed: {error}")))?,
        ImageFormat::Jpeg => {
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, options.quality)
                .write_image(
                    panorama.as_rgb8(),
                    panorama.width(),
                    panorama.height(),
                    image::ExtendedColorType::Rgb8,
                )
                .map_err(|error| Error::Media(format!("encoding JPEG output failed: {error}")))?
        }
    }
    writer
        .flush()
        .map_err(|error| crate::error::io_error(writer.get_ref().path(), error))?;
    drop(writer);
    file.sync_all()
        .map_err(|error| crate::error::io_error(file.path(), error))?;
    let sealed = file
        .finish()
        .map_err(|error| crate::error::io_error(&output, error))?;
    context.check_cancelled()?;
    created
        .publish(sealed, name)
        .map_err(|e| publication_error(&output, e))
}

fn create_output(directory: &OutputDirectory, name: &OsStr) -> Result<WritableFile> {
    #[cfg(target_os = "macos")]
    directory
        .require_publication()
        .map_err(|e| crate::error::io_error(directory.path(), e))?;
    let temporary = temporary_output_path(Path::new(name));
    WritableFile::create(directory, temporary.as_os_str())
        .map_err(|error| crate::error::io_error(directory.path().join(temporary), error))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectionKind {
    Indices,
    IndexedTimestamps,
    Timestamps,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SelectionTarget {
    time: Duration,
    output_key: u64,
}

struct SelectionPlan {
    kind: SelectionKind,
    targets: Vec<SelectionTarget>,
    next: usize,
}

impl SelectionPlan {
    fn check_count(count: u128) -> Result<()> {
        if count > MAX_SELECTIONS as u128 {
            return Err(Error::InvalidMedia(format!(
                "frame selection exceeds the {MAX_SELECTIONS}-frame safety limit"
            )));
        }
        Ok(())
    }

    fn new(selection: &FrameSelection) -> Result<Self> {
        let (kind, values) = match *selection {
            FrameSelection::Indices(ref values) => {
                Self::check_count(values.len() as u128)?;
                let targets = values
                    .iter()
                    .map(|&index| (index, Duration::ZERO))
                    .collect::<Vec<_>>();
                (SelectionKind::Indices, targets)
            }
            FrameSelection::Timestamps(ref values) => {
                Self::check_count(values.len() as u128)?;
                let targets = values
                    .iter()
                    .map(|&duration| {
                        duration_to_i64_micros(duration).map(|value| (value as u64, duration))
                    })
                    .collect::<Result<Vec<_>>>()?;
                (SelectionKind::Timestamps, targets)
            }
            FrameSelection::SampledRange {
                start,
                end,
                frames_per_second_milli,
            } => {
                if start > end {
                    return Err(Error::InvalidMedia(
                        "sampled frame range starts after it ends".into(),
                    ));
                }
                if frames_per_second_milli == 0 {
                    return Err(Error::InvalidMedia(
                        "sampled frame rate must be greater than zero".into(),
                    ));
                }
                if frames_per_second_milli > 1_000_000_000 {
                    return Err(Error::InvalidMedia("sampled frame rate is too high".into()));
                }
                duration_to_i64_micros(end)?;
                let rate = u128::from(frames_per_second_milli);
                let count = (end - start).as_nanos() * rate / 1_000_000_000_000 + 1;
                Self::check_count(count)?;
                // Derive each grid point independently. Floor the seek to the
                // nanosecond so an exact rational source frame remains eligible.
                let values = (0..count)
                    .map(|index| {
                        let ns = index * 1_000_000_000_000 / rate;
                        let time = start
                            + Duration::new(
                                (ns / 1_000_000_000) as u64,
                                (ns % 1_000_000_000) as u32,
                            );
                        let key = start.as_micros() + (index * 1_000_000_000 + rate / 2) / rate;
                        (key as u64, time)
                    })
                    .collect();
                (SelectionKind::Timestamps, values)
            }
        };

        if values.is_empty() {
            return Err(Error::InvalidMedia(
                "frame selection must contain at least one frame".into(),
            ));
        }
        let mut values = values;
        values.sort_unstable();
        values.dedup();
        if values.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err(Error::InvalidMedia(
                "distinct timestamp requests share an output filename".into(),
            ));
        }
        let targets = values
            .into_iter()
            .map(|(output_key, time)| SelectionTarget { time, output_key })
            .collect();
        Ok(Self {
            kind,
            targets,
            next: 0,
        })
    }

    fn len(&self) -> usize {
        self.targets.len()
    }

    fn remaining(&self) -> usize {
        self.targets.len() - self.next
    }

    fn is_complete(&self) -> bool {
        self.next == self.targets.len()
    }

    fn resolve_times(
        &mut self,
        track: &crate::container::PresentationTrack,
    ) -> Result<Option<MotionSelection>> {
        let (first, last) = match self.kind {
            SelectionKind::Indices => {
                for target in &mut self.targets {
                    let nanos = usize::try_from(target.output_key)
                        .ok()
                        .and_then(|index| track.relative_nanos(index))
                        .ok_or_else(|| {
                            Error::InvalidMedia(format!(
                                "frame index {} is outside the recording",
                                target.output_key
                            ))
                        })?;
                    target.time = Duration::from_nanos(nanos);
                }
                self.kind = SelectionKind::IndexedTimestamps;
                (
                    self.targets[0].output_key as usize,
                    self.targets[self.targets.len() - 1].output_key as usize,
                )
            }
            SelectionKind::Timestamps => {
                let first = track.at_or_after(self.targets[0].time);
                let last = track.at_or_after(self.targets[self.targets.len() - 1].time);
                if last >= track.micros.len() {
                    return Ok(None);
                }
                (first, last)
            }
            SelectionKind::IndexedTimestamps => unreachable!("selection is resolved only once"),
        };
        Ok(Some(MotionSelection::Ordinals { first, last }))
    }

    fn first_seek_timestamp(&self) -> Duration {
        self.targets[0].time
    }

    fn take_matches(
        &mut self,
        current: u64,
        before: impl Fn(Duration) -> bool,
    ) -> Result<Vec<String>> {
        let mut matches = Vec::new();
        while let Some(target) = self.targets.get(self.next) {
            if match self.kind {
                SelectionKind::Timestamps => before(target.time),
                _ => current < target.output_key,
            } {
                break;
            }
            if self.kind != SelectionKind::Timestamps && current != target.output_key {
                return Err(Error::InvalidMedia(format!(
                    "decoded video skipped requested frame index {}",
                    target.output_key
                )));
            }
            matches.push(match self.kind {
                SelectionKind::Indices | SelectionKind::IndexedTimestamps => {
                    format!("{:08}", target.output_key)
                }
                SelectionKind::Timestamps => format!("{:016}", target.output_key),
            });
            self.next += 1;
        }
        Ok(matches)
    }
}

fn duration_to_i64_micros(duration: Duration) -> Result<i64> {
    i64::try_from(duration.as_micros())
        .map_err(|_| Error::InvalidMedia("video export timestamp is too large".into()))
}

fn duration_from_timestamp(timestamp: FrameTimestamp) -> Option<Duration> {
    match timestamp {
        FrameTimestamp::Pts(value) if value >= 0 => Some(Duration::from_micros(value as u64)),
        _ => None,
    }
}

fn emit_progress(
    context: &ExportContext,
    phase: ExportPhase,
    completed: u64,
    total: u64,
    media_time: Option<Duration>,
    started: Instant,
) {
    let elapsed = started.elapsed();
    let estimated_remaining = if completed == 0 || completed >= total {
        None
    } else {
        elapsed
            .checked_div(u32::try_from(completed).unwrap_or(u32::MAX))
            .and_then(|per_frame| per_frame.checked_mul((total - completed) as u32))
    };
    context.emit(ExportEvent::Progress(ExportProgress {
        phase,
        completed,
        total: Some(total),
        media_time,
        elapsed,
        estimated_remaining,
    }));
}

fn emit_video_progress(
    context: &ExportContext,
    phase: ExportPhase,
    completed: u64,
    total: Option<u64>,
    media_time: Option<Duration>,
    started: Instant,
) {
    let elapsed = started.elapsed();
    let estimated_remaining = total.and_then(|total| {
        if completed == 0 || completed >= total {
            None
        } else {
            elapsed
                .checked_div(u32::try_from(completed).unwrap_or(u32::MAX))
                .and_then(|per_frame| per_frame.checked_mul((total - completed) as u32))
        }
    });
    context.emit(ExportEvent::Progress(ExportProgress {
        phase,
        completed,
        total,
        media_time,
        elapsed,
        estimated_remaining,
    }));
}

fn media_error(action: &str, error: ffmpeg::Error) -> Error {
    Error::Media(format!("{action} failed: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PanoramaFrame;
    use std::fs::File;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    fn test_context() -> ExportContext {
        let (events, _) = crossbeam_channel::bounded(32);
        ExportContext {
            cancel: Arc::new(AtomicBool::new(false)),
            events,
            warnings: Default::default(),
        }
    }

    #[test]
    fn mixed_format_seam_analysis_ignores_excluded_housing_chroma() {
        use crate::{CameraModel, ResolvedLensGeometry, SeamMode};
        ffmpeg::init().unwrap();
        let size = 128_u32;
        // The registered X5 117 mask over an independently specified xi=2
        // camera makes excluded chroma adjacent to usable overlap samples.
        let mut calibration =
            crate::calibration::synthetic_dual_fisheye_calibration(size, size).unwrap();
        calibration.camera_model = Some(CameraModel::X5);
        calibration.lens_geometry = [Some(ResolvedLensGeometry {
            full_fov_degrees: 188.0,
            blend_angle_degrees: 184.0,
            blend_angle_recorded: false,
        }); 2];
        for lens in &mut calibration.lenses {
            lens.lens_type = 117;
            lens.xi = Some(2.0);
            lens.fx = f64::from(size) * 0.86;
            lens.fy = lens.fx;
        }
        let cpu = CpuStitcher::new();
        let masks = cpu
            .mask_cache()
            .prepare([(size, size); 2], &calibration)
            .unwrap();
        let mask = masks[0].as_ref().expect("registered housing mask");
        let levels: [Vec<u8>; 2] = std::array::from_fn(|index| {
            let lens = &calibration.lenses[index];
            (0..size * size)
                .map(|i| {
                    let nx = (f64::from(i % size) - f64::from(size) * 0.5) / lens.fx;
                    let ny = -(f64::from(i / size) - f64::from(size) * 0.5) / lens.fy;
                    let radius_squared = nx * nx + ny * ny;
                    // Invert u=X/(Z+xi), v=Y/(Z+xi), X²+Y²+Z²=1.
                    let discriminant = 1.0 - 3.0 * radius_squared;
                    if discriminant < 0.0 {
                        return 0;
                    }
                    let z = (-2.0 * radius_squared + discriminant.sqrt()) / (1.0 + radius_squared);
                    let body = lens.orientation.inverse().rotate_vector([
                        nx * (z + 2.0),
                        ny * (z + 2.0),
                        z,
                    ]);
                    let phi = body[1].atan2(body[0])
                        - if index == 1 {
                            0.8_f64.to_radians()
                        } else {
                            0.0
                        };
                    let theta = body[0].hypot(body[1]).atan2(body[2]);
                    let value = 0.5
                        + 0.14 * (17.0 * phi).sin()
                        + 0.13 * (43.0 * phi + 19.0 * theta).cos()
                        + 0.1 * (14.0 * theta).sin();
                    (value * 255.0).round().clamp(0.0, 255.0) as u8
                })
                .collect()
        });
        let yuv = |poison| {
            let mut frame = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::YUV420P, size, size);
            frame.set_color_range(ffmpeg::util::color::Range::JPEG);
            frame.set_color_space(ffmpeg::util::color::Space::BT709);
            // SAFETY: this test owns the live AVFrame; only its chroma metadata
            // changes, because ffmpeg-next exposes no setter for this field.
            unsafe {
                (*frame.as_mut_ptr()).chroma_location =
                    ffmpeg::util::chroma::Location::Center.into();
            }
            let stride = frame.stride(0);
            for y in 0..size as usize {
                frame.data_mut(0)[y * stride..y * stride + size as usize]
                    .copy_from_slice(&levels[0][y * size as usize..(y + 1) * size as usize]);
            }
            let mut changed = 0;
            for plane in [1, 2] {
                frame.data_mut(plane).fill(128);
                let stride = frame.stride(plane);
                for y in 0..size as usize / 2 {
                    for x in 0..size as usize / 2 {
                        // A chroma cell is unsupported when any of its four
                        // luma pixels is excluded. Poison boundary-straddling
                        // cells too, leaving fully supported chroma untouched.
                        if (y * 2..y * 2 + 2).any(|yy| {
                            (x * 2..x * 2 + 2)
                                .any(|xx| mask.weights[yy * size as usize + xx] == 0.0)
                        }) {
                            frame.data_mut(plane)[y * stride + x] = poison;
                            changed += 1;
                        }
                    }
                }
            }
            assert!(changed > 0, "fixture must contain excluded chroma");
            frame
        };
        let clean = yuv(128);
        let poisoned = yuv(255);
        let mut rgb = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::RGB24, size, size);
        let stride = rgb.stride(0);
        for y in 0..size as usize {
            for x in 0..size as usize {
                rgb.data_mut(0)[y * stride + x * 3..y * stride + x * 3 + 3]
                    .fill(levels[1][y * size as usize + x]);
            }
        }
        assert!(DecodedVideoFrame::borrow(&clean)
            .stitch_source()
            .unwrap()
            .is_some());
        assert!(DecodedVideoFrame::borrow(&rgb)
            .stitch_source()
            .unwrap()
            .is_none());
        let motion = FrameMotion::global(Orientation::IDENTITY).unwrap();
        let projection = EquirectangularProjection {
            width: 512,
            height: 256,
        };
        let cancel = AtomicBool::new(false);
        let render = |first: &ffmpeg::frame::Video| {
            let mut session =
                StitchSession::try_open(BackendAttempt::Cpu, ProcessingBackend::Cpu, None).unwrap();
            session
                .configure_seam(&StitchConfig {
                    seam_mode: SeamMode::Dynamic,
                    ..Default::default()
                })
                .unwrap();
            let frame = session
                .stitch(
                    SynchronizedPair {
                        frames: [
                            DecodedVideoFrame::borrow(first),
                            DecodedVideoFrame::borrow(&rgb),
                        ],
                    },
                    &calibration,
                    projection,
                    &motion,
                    &cancel,
                    None,
                )
                .unwrap();
            (frame, session.current_plan.unwrap())
        };
        let (expected, plan) = render(&clean);
        assert!(
            plan.confidence_coverage() > 0.01,
            "test requires accepted correspondences"
        );
        let (actual, _) = render(&poisoned);
        let output_differences = actual
            .as_rgb8()
            .iter()
            .zip(expected.as_rgb8())
            .filter(|(a, b)| a != b)
            .count();
        assert_eq!(
            output_differences, 0,
            "excluded chroma changed mixed-format output"
        );

        // Test contamination at the analysis-input boundary. Confidence filtering
        // may correctly reject an artifact; do not require the solver to amplify
        // excluded edge colors into a visible geometric error.
        let converted = |first| {
            RgbFrameConverter::default()
                .convert(&DecodedVideoFrame::borrow(first))
                .unwrap()
        };
        let covered_differences = |first: &LensFrame, second: &LensFrame| {
            first
                .as_rgb8()
                .as_chunks::<3>()
                .0
                .iter()
                .zip(second.as_rgb8().as_chunks::<3>().0)
                .enumerate()
                .filter(|(i, (a, b))| mask.weights[*i] > 0.0 && a != b)
                .count()
        };
        assert!(
            covered_differences(&converted(&clean), &converted(&poisoned)) > 0,
            "plain RGB conversion must expose excluded chroma inside source support"
        );
        let repaired = |first| {
            convert_masked_rgb(
                &mut std::array::from_fn(|_| RgbFrameConverter::default()),
                &mut StitchPlanner::new(),
                &[
                    DecodedVideoFrame::borrow(first),
                    DecodedVideoFrame::borrow(&rgb),
                ],
                &calibration,
            )
            .unwrap()
        };
        let clean_inputs = repaired(&clean);
        let poisoned_inputs = repaired(&poisoned);
        assert_eq!(
            covered_differences(&clean_inputs[0], &poisoned_inputs[0]),
            0,
            "analysis and rendering must observe no excluded chroma"
        );

        // A supported chroma perturbation must survive repair. This rules out
        // an implementation that passes by discarding chroma or replacing input.
        let mut supported = yuv(128);
        let center = size as usize / 2;
        assert!((center..center + 2)
            .all(|y| { (center..center + 2).all(|x| mask.weights[y * size as usize + x] > 0.99) }));
        let stride = supported.stride(1);
        supported.data_mut(1)[center / 2 * stride + center / 2] = 255;
        assert!(
            covered_differences(&clean_inputs[0], &repaired(&supported)[0]) > 0,
            "supported chroma must remain observable after repair"
        );
    }

    #[test]
    fn hdr_video_declarations_cannot_be_hidden_by_duplicate_sdr() {
        for space in [3, 4] {
            // Tag 205 followed by an additional BT.709 declaration.
            let metadata =
                crate::container::decode_metadata_record(&[0xe8, 0x0c, space, 0xe8, 0x0c, 1])
                    .unwrap();
            assert!(matches!(
                validate_color_metadata(&metadata, ColorConversion::Auto, true),
                Err(Error::MissingCapability(_))
            ));
            assert!(validate_color_metadata(&metadata, ColorConversion::Preserve, false).is_ok());
        }
    }

    #[test]
    fn conflicting_shooting_parameters_cannot_hide_dolby_in_preserve() {
        for wire in [
            &[0xa2, 13, 4, 64, 3, 64, 1][..],
            &[0xa2, 13, 4, 64, 1, 64, 3],
            &[0xa2, 13, 2, 64, 1, 0xa2, 13, 2, 64, 3],
            &[0xa2, 13, 2, 64, 3, 0xa2, 13, 2, 64, 1],
            &[0xa2, 13, 1, 64, 0xa2, 13, 2, 64, 3],
            &[0xa2, 13, 2, 64, 3, 0xa2, 13, 1, 64],
            &[0xa2, 13, 3, 64, 3, 64],
            &[0xa2, 13, 4, 66, 0, 64, 3],
        ] {
            let metadata = crate::container::decode_metadata_record(wire).unwrap();
            assert!(metadata.recorded_color_mode_invalid);
            assert!(metadata.recorded_color_mode.is_none());
            assert!(validate_color_metadata(&metadata, ColorConversion::Auto, true).is_err());
            assert!(
                matches!(
                    validate_color_metadata(&metadata, ColorConversion::Preserve, true),
                    Err(Error::MissingCapability(_))
                ),
                "{wire:?}"
            );
            validate_color_metadata(&metadata, ColorConversion::Preserve, false).unwrap();
        }
        let repeated =
            crate::container::decode_metadata_record(&[0xa2, 13, 4, 64, 3, 64, 3]).unwrap();
        assert_eq!(repeated.recorded_color_mode, Some(RecordedColorMode::Dolby));
        let non_hdr =
            crate::container::decode_metadata_record(&[0xa2, 13, 4, 64, 1, 64, 2]).unwrap();
        validate_color_metadata(&non_hdr, ColorConversion::Preserve, true).unwrap();
    }

    #[test]
    fn metadata_color_validation_handles_sdr_and_ilog_without_resources() {
        let mut metadata = InsvMetadata {
            camera_name: Some("Insta360 X5".into()),
            recorded_color_mode: Some(RecordedColorMode::Dolby),
            ..InsvMetadata::default()
        };
        for conversion in [ColorConversion::Auto, ColorConversion::Preserve] {
            validate_color_metadata(&metadata, conversion, false).unwrap();
            assert!(matches!(
                validate_color_metadata(&metadata, conversion, true),
                Err(Error::MissingCapability(_))
            ));
        }
        assert!(validate_color_metadata(&metadata, ColorConversion::ILogToRec709, false).is_err());
        metadata.recorded_color_mode = Some(RecordedColorMode::ILog);
        validate_color_metadata(&metadata, ColorConversion::Auto, true).unwrap();
        metadata.camera_name = Some("Insta360 X4".into());
        assert!(matches!(
            validate_color_metadata(&metadata, ColorConversion::Auto, false),
            Err(Error::MissingCapability(_))
        ));
        validate_color_metadata(&metadata, ColorConversion::Preserve, true).unwrap();
        metadata.recorded_color_mode_invalid = true;
        assert!(matches!(
            validate_color_metadata(&metadata, ColorConversion::Auto, false),
            Err(Error::InvalidMedia(_))
        ));
        validate_color_metadata(&metadata, ColorConversion::Preserve, false).unwrap();
    }

    #[test]
    fn ilog_selection_requires_the_recorded_profile_and_matching_camera() {
        let mut metadata = InsvMetadata {
            camera_name: Some("Insta360 X5".into()),
            ..InsvMetadata::default()
        };
        assert!(resolve_color_lut(&metadata, ColorConversion::Auto)
            .unwrap()
            .is_none());
        metadata.gamma_mode = Some("log".into());
        assert!(resolve_color_lut(&metadata, ColorConversion::Auto)
            .unwrap()
            .is_none());
        assert!(resolve_color_lut(&metadata, ColorConversion::ILogToRec709)
            .unwrap()
            .is_some());
        metadata.gamma_mode = Some("I_Log".into());
        assert!(resolve_color_lut(&metadata, ColorConversion::Auto)
            .unwrap()
            .is_none());
        for mode in [RecordedColorMode::Standard, RecordedColorMode::Dolby] {
            metadata.recorded_color_mode = Some(mode);
            assert!(resolve_color_lut(&metadata, ColorConversion::Auto)
                .unwrap()
                .is_none());
            assert!(matches!(
                resolve_color_lut(&metadata, ColorConversion::ILogToRec709),
                Err(Error::InvalidMedia(_))
            ));
        }
        metadata.recorded_color_mode = Some(RecordedColorMode::ILog);
        assert!(resolve_color_lut(&metadata, ColorConversion::Preserve)
            .unwrap()
            .is_none());
        let lut = resolve_color_lut(&metadata, ColorConversion::Auto)
            .unwrap()
            .unwrap();
        assert_eq!(lut.size(), 65);
        assert_ne!(lut.sample([0.5; 3]), [0.5; 3]);
        metadata.camera_name = Some("Insta360 X6".into());
        let x6 = resolve_color_lut(&metadata, ColorConversion::Auto)
            .unwrap()
            .unwrap();
        assert_eq!(x6.size(), 65);
        assert_ne!(x6.sample([0.5; 3]), lut.sample([0.5; 3]));
        for component in x6.sample([0.5; 3]) {
            assert!((component - 0.540_207_5).abs() < 1e-6);
        }
        for name in ["Insta360 Ace Pro 2", "Insta360 Luna"] {
            metadata.camera_name = Some(name.into());
            let profile = resolve_color_lut(&metadata, ColorConversion::Auto)
                .unwrap()
                .unwrap();
            assert_ne!(profile.sample([0.5; 3]), [0.5; 3]);
        }
        metadata.camera_name = Some("Insta360 X4".into());
        assert!(matches!(
            resolve_color_lut(&metadata, ColorConversion::Auto),
            Err(Error::MissingCapability(_))
        ));
    }

    #[test]
    fn invalid_capture_color_cannot_fall_back_to_the_gamma_marker() {
        let metadata = InsvMetadata {
            camera_name: Some("Insta360 X5".into()),
            gamma_mode: Some("I_Log".into()),
            recorded_color_mode_invalid: true,
            ..InsvMetadata::default()
        };
        for policy in [ColorConversion::Auto, ColorConversion::ILogToRec709] {
            assert!(matches!(
                resolve_color_lut(&metadata, policy),
                Err(Error::InvalidMedia(_))
            ));
        }
        assert!(resolve_color_lut(&metadata, ColorConversion::Preserve)
            .unwrap()
            .is_none());
    }

    #[test]
    fn rgb_conversion_produces_limited_range_luma_and_neutral_chroma() {
        ffmpeg::init().unwrap();
        for (rgb_level, expected_y) in [(0, 16_u8), (255, 235_u8)] {
            let mut rgb = allocate_video_frame(ffmpeg::format::Pixel::RGB24, 32, 16).unwrap();
            rgb.data_mut(0).fill(rgb_level);
            let mut yuv = allocate_video_frame(ffmpeg::format::Pixel::YUV420P, 32, 16).unwrap();
            let mut scaler = rgb_to_yuv_scaler(32, 16).unwrap();
            scale_video_frame(&mut scaler, &rgb, &mut yuv).unwrap();
            for (plane, expected) in [expected_y, 128, 128].into_iter().enumerate() {
                let width = yuv.plane_width(plane) as usize;
                for row in 0..yuv.plane_height(plane) as usize {
                    let offset = row * yuv.stride(plane);
                    assert!(yuv.data(plane)[offset..offset + width]
                        .iter()
                        .all(|value| value.abs_diff(expected) <= 1));
                }
            }
        }
    }

    #[test]
    fn converted_video_uses_bt709_matrix_and_limited_range() {
        ffmpeg::init().unwrap();
        let mut rgb = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::RGB24, 32, 16);
        let stride = rgb.stride(0);
        for row in rgb.data_mut(0).chunks_exact_mut(stride).take(16) {
            row[..32 * 3].as_chunks_mut::<3>().0.fill([255, 0, 0]);
        }
        let mut yuv = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::YUV420P, 32, 16);
        rgb_to_yuv_scaler(32, 16)
            .unwrap()
            .run(&rgb, &mut yuv)
            .unwrap();
        // BT.709 limited-range red: Y=16+219*0.2126, Cb=128-224*0.2126/1.8556,
        // Cr=128+224*(1-0.2126)/1.5748. BT.601 would give Y approximately 81.
        for (plane, expected) in [63_u8, 102, 240].into_iter().enumerate() {
            assert!(yuv.data(plane)[0].abs_diff(expected) <= 1);
        }
        yuv.set_color_range(ffmpeg::util::color::Range::MPEG);
        yuv.set_color_space(ffmpeg::util::color::Space::BT709);
        let decoded = DecodedVideoFrame::new(yuv);
        let recovered = RgbFrameConverter::default().convert(&decoded).unwrap();
        for (actual, expected) in recovered.as_rgb8()[..3].iter().zip([255_u8, 0, 0]) {
            assert!(
                actual.abs_diff(expected) <= 2,
                "BT.709 conversion did not recover red"
            );
        }
    }

    #[test]
    fn ten_bit_adjacent_codes_survive_stitching_and_hevc_color_conversion() {
        use ffmpeg::format::Pixel;
        ffmpeg::init().unwrap();
        let render = |backend| {
            let calibration =
                crate::calibration::synthetic_dual_fisheye_calibration(32, 32).unwrap();
            let projection = EquirectangularProjection {
                width: 64,
                height: 32,
            };
            let motion = FrameMotion::global(Orientation::IDENTITY).unwrap();
            let mut session =
                StitchSession::select(backend, backend, None, &test_context()).unwrap();
            for (format, shift, big_endian) in [
                (Pixel::YUV420P10LE, 0, false),
                (Pixel::P010LE, 6, false),
                (Pixel::YUV420P10BE, 0, true),
                (Pixel::P010BE, 6, true),
            ] {
                // Both of these neutral grays round to the same 8-bit value.
                let mut previous = [None, None];
                for code in [500u16, 501] {
                    let mut source = ffmpeg::frame::Video::new(format, 32, 32);
                    source.set_color_space(ffmpeg::util::color::Space::BT709);
                    source.set_color_range(ffmpeg::util::color::Range::MPEG);
                    for plane in 0..source.planes() {
                        let value = if plane == 0 { code } else { 512 } << shift;
                        let bytes = if big_endian {
                            value.to_be_bytes()
                        } else {
                            value.to_le_bytes()
                        };
                        source.data_mut(plane).as_chunks_mut::<2>().0.fill(bytes);
                    }
                    let pair = SynchronizedPair {
                        frames: std::array::from_fn(|_| DecodedVideoFrame::borrow(&source)),
                    };
                    let StitchedVideoFrame::Rgb10(_, pixels) = session
                        .stitch_video_ten(
                            pair,
                            &calibration,
                            projection,
                            &motion,
                            &AtomicBool::new(false),
                        )
                        .unwrap()
                    else {
                        panic!("expected RGB10");
                    };
                    let center = ((16 * 64) + 32) * 4;
                    let pixel = u32::from_le_bytes(pixels[center..center + 4].try_into().unwrap());
                    let expected = ((f32::from(code) - 64.0) * 1023.0 / 876.0).round() as u32;
                    assert_eq!(pixel, expected * 0x100401, "{backend:?} {format:?} {code}");
                    for (index, output) in
                        [Pixel::YUV420P10LE, Pixel::P010LE].into_iter().enumerate()
                    {
                        let mut rgb = allocate_video_frame(Pixel::X2RGB10LE, 64, 32).unwrap();
                        copy_rgb_into_frame(&pixels, &mut rgb).unwrap();
                        let mut yuv = allocate_video_frame(output, 64, 32).unwrap();
                        let mut scaler = rgb_scaler(64, 32, Pixel::X2RGB10LE, output).unwrap();
                        scale_video_frame(&mut scaler, &rgb, &mut yuv).unwrap();
                        let start = yuv.stride(0) * 16 + 32 * 2;
                        let luma =
                            u16::from_le_bytes(yuv.data(0)[start..start + 2].try_into().unwrap());
                        let actual = if output == Pixel::P010LE {
                            luma >> 6
                        } else {
                            luma
                        };
                        // libswscale can round the RGB-to-limited-range conversion
                        // one code high. Adjacent input values must remain distinct.
                        assert!(
                            actual.abs_diff(code) <= 1,
                            "{backend:?} {format:?} to {output:?} {code} became {actual}"
                        );
                        if let Some(lower) = previous[index].replace(actual) {
                            assert!(
                                actual > lower,
                                "ten-bit samples collapsed on {backend:?} {format:?} to {output:?}"
                            );
                        }
                    }
                }
            }
        };
        render(ProcessingBackend::Cpu);
        #[cfg(feature = "gpu")]
        if crate::gpu::available_adapters().is_empty() {
            assert!(
                std::env::var_os("INSTA360_RS_REQUIRE_GPU").is_none(),
                "required GPU unavailable"
            );
        } else {
            render(ProcessingBackend::Gpu);
        }
    }

    #[test]
    fn ten_bit_x6_lut_uses_unrounded_chroma_on_cpu_and_gpu() {
        use ffmpeg::format::Pixel;
        ffmpeg::init().unwrap();
        let metadata = InsvMetadata {
            camera_name: Some("Insta360 X6".into()),
            recorded_color_mode: Some(RecordedColorMode::ILog),
            ..Default::default()
        };
        let lut = resolve_color_lut(&metadata, ColorConversion::Auto)
            .unwrap()
            .unwrap();
        // Two equivalent native layouts with a non-neutral full-range signal.
        // Compute the expected color independently of either renderer.
        let [y, cb, cr] = [503u16, 427, 628];
        let luma = f32::from(y) / 1023.0;
        let blue = (f32::from(cb) - 512.0) / 1023.0;
        let red = (f32::from(cr) - 512.0) / 1023.0;
        let converted = lut
            .sample([
                luma + 1.5748 * red,
                luma - 0.187324 * blue - 0.468124 * red,
                luma + 1.8556 * blue,
            ])
            .map(|c| (c.clamp(0.0, 1.0) * 1023.0).round() as u32);
        let frames = [Pixel::YUV420P10LE, Pixel::P010LE].map(|format| {
            let mut source = ffmpeg::frame::Video::new(format, 32, 32);
            source.set_color_range(ffmpeg::util::color::Range::JPEG);
            source.set_color_space(ffmpeg::util::color::Space::BT709);
            for plane in 0..source.planes() {
                let (words, _) = source.data_mut(plane).as_chunks_mut::<2>();
                for (index, word) in words.iter_mut().enumerate() {
                    let value = match (format, plane) {
                        (Pixel::P010LE, 0) => y << 6,
                        (Pixel::P010LE, _) => [cb, cr][index % 2] << 6,
                        _ => [y, cb, cr][plane],
                    };
                    word.copy_from_slice(&value.to_le_bytes());
                }
            }
            source
        });
        let calibration = crate::calibration::synthetic_dual_fisheye_calibration(32, 32).unwrap();
        let projection = EquirectangularProjection {
            width: 64,
            height: 32,
        };
        let motion = FrameMotion::global(Orientation::IDENTITY).unwrap();
        let render = |backend| {
            let mut session =
                StitchSession::select(backend, backend, None, &test_context()).unwrap();
            session.set_color_lut(Some(Arc::clone(&lut)));
            let pair = SynchronizedPair {
                frames: frames.each_ref().map(DecodedVideoFrame::borrow),
            };
            let StitchedVideoFrame::Rgb10(_, pixels) = session
                .stitch_video_ten(
                    pair,
                    &calibration,
                    projection,
                    &motion,
                    &AtomicBool::new(false),
                )
                .unwrap()
            else {
                panic!("expected RGB10");
            };
            for x in [0, 32] {
                let start = ((16 * 64) + x) * 4;
                let pixel = u32::from_le_bytes(pixels[start..start + 4].try_into().unwrap());
                let rgb = [(pixel >> 20) & 1023, (pixel >> 10) & 1023, pixel & 1023];
                for (actual, expected) in rgb.into_iter().zip(converted) {
                    assert!(
                        actual.abs_diff(expected) <= 1,
                        "{backend:?} lens {x} expected {converted:?}, received {rgb:?}"
                    );
                }
            }
        };
        render(ProcessingBackend::Cpu);
        #[cfg(feature = "gpu")]
        if !crate::gpu::available_adapters().is_empty() {
            render(ProcessingBackend::Gpu);
        }
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn p010_gpu_media_preserves_precision_conversion_before_rgb_upload() {
        ffmpeg::init().unwrap();
        if crate::gpu::available_adapters().is_empty() {
            assert!(
                std::env::var_os("INSTA360_RS_REQUIRE_GPU").is_none(),
                "required GPU unavailable"
            );
            return;
        }
        let mut frame = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::P010LE, 32, 32);
        frame.set_color_space(ffmpeg::util::color::Space::BT709);
        frame.set_color_range(ffmpeg::util::color::Range::MPEG);
        frame.set_pts(Some(57));
        for plane in 0..2 {
            let (samples, _) = frame.data_mut(plane).as_chunks_mut::<2>();
            for (index, sample) in samples.iter_mut().enumerate() {
                let value: u16 = if plane == 0 {
                    64 + (index % 877) as u16
                } else {
                    384 + (index % 257) as u16
                };
                sample.copy_from_slice(&(value << 6).to_le_bytes());
            }
        }
        let original = [frame.data(0).to_vec(), frame.data(1).to_vec()];
        let decoded = DecodedVideoFrame::borrow(&frame);
        assert!(decoded.gpu_nv12().unwrap().is_none());
        assert!(decoded.gpu_yuv420().unwrap().is_none());
        let lenses =
            std::array::from_fn(|_| RgbFrameConverter::default().convert(&decoded).unwrap());
        let gpu = crate::gpu::GpuStitcher::new().unwrap();
        let calibration = crate::calibration::synthetic_dual_fisheye_calibration(32, 32).unwrap();
        let projection = EquirectangularProjection {
            width: 64,
            height: 32,
        };
        let motion =
            FrameMotion::global(Orientation::from_euler_degrees(9.0, 17.0, -3.0).unwrap()).unwrap();
        let expected = gpu
            .stitch_with_motion(&lenses, &calibration, projection, &motion)
            .unwrap();
        let pair = || SynchronizedPair {
            frames: [
                DecodedVideoFrame::borrow(&frame),
                DecodedVideoFrame::borrow(&frame),
            ],
        };
        let mut converters = std::array::from_fn(|_| RgbFrameConverter::default());
        let actual = stitch_decoded_gpu(
            &gpu,
            &mut converters,
            pair(),
            &calibration,
            projection,
            &motion,
        )
        .unwrap();
        assert_eq!(actual.as_rgb8(), expected.as_rgb8());
        assert!(
            converters
                .iter()
                .all(|converter| converter.scaler.is_some()),
            "P010 must retain the precision-aware RGB conversion"
        );
        let video = stitch_decoded_gpu_video(
            &gpu,
            &mut converters,
            pair(),
            &calibration,
            projection,
            &motion,
        )
        .unwrap();
        let StitchedVideoFrame::Rgb(video) = video else {
            panic!("P010 retains RGB export fallback");
        };
        assert_eq!(video.as_rgb8(), expected.as_rgb8());
        assert_eq!(frame.pts(), Some(57));
        assert_eq!(frame.format(), ffmpeg::format::Pixel::P010LE);
        assert!(
            [frame.data(0).to_vec(), frame.data(1).to_vec()] == original,
            "original P010 samples changed"
        );
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn nv12_gpu_media_borrows_original_planes_without_rgb_conversion() {
        ffmpeg::init().unwrap();
        let mut frame = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::NV12, 32, 32);
        frame.set_color_space(ffmpeg::util::color::Space::BT709);
        frame.set_color_range(ffmpeg::util::color::Range::MPEG);
        frame.set_pts(Some(42));
        frame.data_mut(0).fill(112);
        frame.data_mut(1).fill(128);
        let original = [frame.data(0).to_vec(), frame.data(1).to_vec()];
        let decoded = DecodedVideoFrame::borrow(&frame);
        let nv12 = decoded.gpu_nv12().unwrap().unwrap();
        assert_eq!(nv12.y.data.as_ptr(), frame.data(0).as_ptr());
        assert_eq!(nv12.uv.data.as_ptr(), frame.data(1).as_ptr());
        assert_eq!(nv12.uv.stride, frame.stride(1));
        assert!(decoded.gpu_yuv420().unwrap().is_none());
        let high_depth = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::P010LE, 32, 32);
        assert!(DecodedVideoFrame::borrow(&high_depth)
            .gpu_nv12()
            .unwrap()
            .is_none());
        if crate::gpu::available_adapters().is_empty() {
            assert!(
                std::env::var_os("INSTA360_RS_REQUIRE_GPU").is_none(),
                "required GPU unavailable"
            );
            return;
        }
        let gpu = crate::gpu::GpuStitcher::new().unwrap();
        let mut converters = std::array::from_fn(|_| RgbFrameConverter::default());
        let calibration = crate::calibration::synthetic_dual_fisheye_calibration(32, 32).unwrap();
        let projection = EquirectangularProjection {
            width: 64,
            height: 32,
        };
        let motion = FrameMotion::global(Orientation::IDENTITY).unwrap();
        let pair = || SynchronizedPair {
            frames: [
                DecodedVideoFrame::borrow(&frame),
                DecodedVideoFrame::borrow(&frame),
            ],
        };
        let panorama = stitch_decoded_gpu(
            &gpu,
            &mut converters,
            pair(),
            &calibration,
            projection,
            &motion,
        )
        .unwrap();
        assert_eq!((panorama.width(), panorama.height()), (64, 32));
        let video = stitch_decoded_gpu_video(
            &gpu,
            &mut converters,
            pair(),
            &calibration,
            projection,
            &motion,
        )
        .unwrap();
        assert!(video.is_gpu_yuv420());
        assert!(
            converters
                .iter()
                .all(|converter| converter.scaler.is_none()),
            "NV12 must bypass source-resolution RGB conversion"
        );
        assert_eq!(frame.pts(), Some(42));
        assert_eq!(frame.format(), ffmpeg::format::Pixel::NV12);
        assert_eq!(
            [frame.data(0).to_vec(), frame.data(1).to_vec()],
            original,
            "borrowed original changed"
        );
    }

    fn color_test_pair() -> SynchronizedPair<'static> {
        restoration_rgb_pair([64, 96, 128])
    }

    fn restoration_rgb_pair(color: [u8; 3]) -> SynchronizedPair<'static> {
        SynchronizedPair {
            frames: std::array::from_fn(|_| {
                let mut frame = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::RGB24, 32, 32);
                let stride = frame.stride(0);
                for row in frame.data_mut(0).chunks_exact_mut(stride).take(32) {
                    row[..32 * 3].as_chunks_mut::<3>().0.fill(color);
                }
                DecodedVideoFrame::new(frame)
            }),
        }
    }

    #[cfg(feature = "underwater-ai")]
    fn assert_restoration_fixture(frame: &PanoramaFrame, color: [u8; 3], session: &StitchSession) {
        // Identical solid lenses cover the whole synthetic panorama. Check the
        // signal independently before comparing restoration paths with each other.
        for (index, pixel) in frame.as_rgb8().as_chunks::<3>().0.iter().enumerate() {
            assert!(
                pixel.iter().zip(color).all(|(a, b)| a.abs_diff(b) <= 2),
                "before restoration, pixel {index}: {pixel:?}, expected {color:?}, backend {:?}",
                session.report
            );
        }
    }

    #[cfg(all(feature = "gpu", feature = "underwater-ai"))]
    fn restoration_gpu_available() -> bool {
        if !crate::gpu::available_adapters().is_empty() {
            return true;
        }
        assert!(
            std::env::var_os("INSTA360_RS_REQUIRE_GPU").is_none(),
            "required GPU unavailable"
        );
        false
    }

    #[cfg(feature = "underwater-ai")]
    #[test]
    fn restoration_bridge_applies_ai_once_after_color_conversion() {
        ffmpeg::init().unwrap();
        let calibration = crate::calibration::synthetic_dual_fisheye_calibration(32, 32).unwrap();
        let projection = EquirectangularProjection {
            width: 128,
            height: 64,
        };
        let motion = FrameMotion::global(Orientation::IDENTITY).unwrap();
        let cancel = AtomicBool::new(false);
        let options = crate::UnderwaterColorOptions {
            mode: crate::UnderwaterColorMode::Ai,
            ..Default::default()
        };
        let metadata = InsvMetadata {
            camera_name: Some("Insta360 X5".into()),
            recorded_color_mode: Some(RecordedColorMode::ILog),
            ..Default::default()
        };
        let lut = resolve_color_lut(&metadata, ColorConversion::Auto).unwrap();
        for attempt in [BackendAttempt::Cpu, BackendAttempt::Gpu] {
            if attempt == BackendAttempt::Gpu {
                #[cfg(feature = "gpu")]
                if !restoration_gpu_available() {
                    continue;
                }
                #[cfg(not(feature = "gpu"))]
                continue;
            }
            let mut session =
                StitchSession::try_open(attempt, ProcessingBackend::Auto, None).unwrap();
            session.set_color_lut(lut.clone());
            let mut actual =
                underwater_color::UnderwaterProcessor::new(options, Some(30.0)).unwrap();
            let mut reference = crate::underwater::UnderwaterColorSession::prepare(
                options,
                projection.width,
                projection.height,
                30,
                1,
                &crate::assets::BundledAssetProvider,
            )
            .unwrap();
            for (index, (video, continuous, color)) in [
                (false, false, [64, 96, 128]),
                (true, false, [45, 120, 180]),
                (false, true, [80, 110, 140]),
                (true, true, [35, 85, 110]),
            ]
            .into_iter()
            .enumerate()
            {
                let pts = 1_000_000 + index as i64 * 170_000;
                let unprocessed = session
                    .stitch(
                        restoration_rgb_pair(color),
                        &calibration,
                        projection,
                        &motion,
                        &cancel,
                        None,
                    )
                    .unwrap();
                let mut expected_color = color;
                if let Some(lut) = &lut {
                    lut.apply_rgb8(&mut expected_color).unwrap();
                }
                assert_restoration_fixture(&unprocessed, expected_color, &session);
                let mut expected = unprocessed.as_rgb8().to_vec();
                if continuous {
                    reference
                        .process_rgb8_continuous(&mut expected, pts as f64 / 1_000_000.0)
                        .unwrap();
                } else {
                    reference
                        .process_rgb8(&mut expected, pts as f64 / 1_000_000.0)
                        .unwrap();
                }
                assert!(
                    expected != unprocessed.as_rgb8(),
                    "fixture must exercise restoration: {attempt:?}, frame {index}, backend {:?}",
                    session.report
                );
                let frame = if video {
                    match session
                        .stitch_video(
                            restoration_rgb_pair(color),
                            &calibration,
                            projection,
                            &motion,
                            &cancel,
                            Some(actual.frame(pts, continuous)),
                        )
                        .unwrap()
                    {
                        StitchedVideoFrame::Rgb(frame) => frame,
                        _ => panic!("RGB source layouts must retain RGB encoding"),
                    }
                } else {
                    session
                        .stitch(
                            restoration_rgb_pair(color),
                            &calibration,
                            projection,
                            &motion,
                            &cancel,
                            Some(actual.frame(pts, continuous)),
                        )
                        .unwrap()
                };
                assert_eq!(
                    frame.as_rgb8(),
                    expected,
                    "restoration order/cadence at frame {index}"
                );
            }
        }
    }

    #[cfg(all(feature = "gpu", feature = "underwater-ai"))]
    fn restoration_yuv_pair(mixed: bool, luma: u8) -> SynchronizedPair<'static> {
        SynchronizedPair {
            frames: std::array::from_fn(|index| {
                let format = if mixed && index == 1 {
                    ffmpeg::format::Pixel::YUV420P
                } else {
                    ffmpeg::format::Pixel::NV12
                };
                let mut frame = ffmpeg::frame::Video::new(format, 32, 32);
                frame.set_color_space(ffmpeg::util::color::Space::BT709);
                frame.set_color_range(ffmpeg::util::color::Range::MPEG);
                frame.data_mut(0).fill(luma);
                if format == ffmpeg::format::Pixel::NV12 {
                    for uv in frame.data_mut(1).as_chunks_mut::<2>().0 {
                        uv.copy_from_slice(&[148, 102]);
                    }
                } else {
                    frame.data_mut(1).fill(148);
                    frame.data_mut(2).fill(102);
                }
                DecodedVideoFrame::new(frame)
            }),
        }
    }

    #[cfg(all(feature = "gpu", feature = "underwater-ai"))]
    #[test]
    fn restoration_bridge_zero_strength_preserves_gpu_bytes_and_yuv_borrowing() {
        ffmpeg::init().unwrap();
        if !restoration_gpu_available() {
            return;
        }
        let mut session =
            StitchSession::try_open(BackendAttempt::Gpu, ProcessingBackend::Gpu, None).unwrap();
        let calibration = crate::calibration::synthetic_dual_fisheye_calibration(32, 32).unwrap();
        let projection = EquirectangularProjection {
            width: 64,
            height: 32,
        };
        let motion = FrameMotion::global(Orientation::IDENTITY).unwrap();
        let cancel = AtomicBool::new(false);
        let options = crate::UnderwaterColorOptions {
            mode: crate::UnderwaterColorMode::Ai,
            strength: Some(0.0),
            ..Default::default()
        };
        let mut color = underwater_color::UnderwaterProcessor::new(options, Some(30.0)).unwrap();
        // Independent BT.709 limited-range conversion of Y with Cb=148, Cr=102.
        for (index, (luma, rgb)) in [(95, [45, 102, 134]), (141, [99, 155, 188])]
            .into_iter()
            .enumerate()
        {
            let expected = session
                .stitch(
                    restoration_yuv_pair(false, luma),
                    &calibration,
                    projection,
                    &motion,
                    &cancel,
                    None,
                )
                .unwrap();
            assert_restoration_fixture(&expected, rgb, &session);
            let image = session
                .stitch(
                    restoration_yuv_pair(false, luma),
                    &calibration,
                    projection,
                    &motion,
                    &cancel,
                    Some(color.frame(index as i64 * 33_333, true)),
                )
                .unwrap();
            let video = session
                .stitch_video(
                    restoration_yuv_pair(false, luma),
                    &calibration,
                    projection,
                    &motion,
                    &cancel,
                    Some(color.frame(index as i64 * 33_333, false)),
                )
                .unwrap();
            let StitchedVideoFrame::Rgb(video) = video else {
                panic!("zero strength must preserve the RGB encoder path");
            };
            assert_eq!(image.as_rgb8(), expected.as_rgb8());
            assert_eq!(video.as_rgb8(), expected.as_rgb8());
            assert!(session
                .converters
                .iter()
                .all(|converter| converter.scaler.is_none()));
        }
    }

    #[cfg(all(feature = "gpu", feature = "underwater-ai"))]
    #[test]
    fn restoration_bridge_ai_video_reuses_corrected_rgb_for_yuv_and_mixed_layouts() {
        ffmpeg::init().unwrap();
        if !restoration_gpu_available() {
            return;
        }
        let calibration = crate::calibration::synthetic_dual_fisheye_calibration(32, 32).unwrap();
        let projection = EquirectangularProjection {
            width: 64,
            height: 32,
        };
        let motion = FrameMotion::global(Orientation::IDENTITY).unwrap();
        let cancel = AtomicBool::new(false);
        let options = crate::UnderwaterColorOptions {
            mode: crate::UnderwaterColorMode::Ai,
            ..Default::default()
        };
        for mixed in [false, true] {
            let mut session =
                StitchSession::try_open(BackendAttempt::Gpu, ProcessingBackend::Gpu, None).unwrap();
            let mut cpu_reference = mixed.then(|| {
                StitchSession::try_open(BackendAttempt::Cpu, ProcessingBackend::Cpu, None).unwrap()
            });
            let mut image_color =
                underwater_color::UnderwaterProcessor::new(options, Some(30.0)).unwrap();
            let mut video_color =
                underwater_color::UnderwaterProcessor::new(options, Some(30.0)).unwrap();
            // Exercise export's processed-frame clock and preview's source-time clock.
            let continuous = mixed;
            // Independent BT.709 limited-range conversion with Cb=148, Cr=102.
            for (index, (luma, rgb)) in [
                (95, [45, 102, 134]),
                (141, [99, 155, 188]),
                (110, [63, 119, 152]),
            ]
            .into_iter()
            .enumerate()
            {
                let pts = 1_000_000 + index as i64 * 170_000;
                let unprocessed = session
                    .stitch(
                        restoration_yuv_pair(mixed, luma),
                        &calibration,
                        projection,
                        &motion,
                        &cancel,
                        None,
                    )
                    .unwrap();
                if let Some(cpu_reference) = &mut cpu_reference {
                    // Mixed layouts pass through FFmpeg's integer RGB conversion,
                    // whose rounding varies with format and CPU implementation.
                    // Compare stitching after that shared conversion boundary.
                    let expected = cpu_reference
                        .stitch(
                            restoration_yuv_pair(mixed, luma),
                            &calibration,
                            projection,
                            &motion,
                            &cancel,
                            None,
                        )
                        .unwrap();
                    assert_eq!(unprocessed.as_rgb8().len(), expected.as_rgb8().len());
                    for (pixel_index, (pixel, reference)) in unprocessed
                        .as_rgb8()
                        .as_chunks::<3>()
                        .0
                        .iter()
                        .zip(expected.as_rgb8().as_chunks::<3>().0)
                        .enumerate()
                    {
                        // These blue fixtures have three positive, increasing,
                        // unsaturated channels. Two black renders must not pass.
                        assert!(
                            0 < reference[0]
                                && reference[0] < reference[1]
                                && reference[1] < reference[2]
                                && reference[2] < 255,
                            "invalid CPU fixture: frame {index}, pixel {pixel_index}: {reference:?}"
                        );
                        assert!(
                            pixel.iter().zip(reference).all(|(a, b)| a.abs_diff(*b) <= 2),
                            "before restoration, mixed={mixed}, frame {index}, pixel {pixel_index}: \
                             {pixel:?}, CPU reference {reference:?}, backend {:?}",
                            session.report
                        );
                    }
                } else {
                    assert_restoration_fixture(&unprocessed, rgb, &session);
                }
                let image = session
                    .stitch(
                        restoration_yuv_pair(mixed, luma),
                        &calibration,
                        projection,
                        &motion,
                        &cancel,
                        Some(image_color.frame(pts, continuous)),
                    )
                    .unwrap();
                assert!(
                    image.as_rgb8() != unprocessed.as_rgb8(),
                    "AI must change fixture colors: mixed={mixed}, frame {index}, backend {:?}",
                    session.report
                );
                let video = session
                    .stitch_video(
                        restoration_yuv_pair(mixed, luma),
                        &calibration,
                        projection,
                        &motion,
                        &cancel,
                        Some(video_color.frame(pts, continuous)),
                    )
                    .unwrap();
                if mixed {
                    let StitchedVideoFrame::Rgb(video) = video else {
                        panic!("mixed layouts retain RGB encoding");
                    };
                    assert_eq!(video.as_rgb8(), image.as_rgb8());
                    assert!(session
                        .converters
                        .iter()
                        .all(|converter| converter.scaler.is_some()));
                } else {
                    let StitchedVideoFrame::Yuv420(video) = video else {
                        panic!("native NV12 keeps direct YUV encoding with AI restoration");
                    };
                    let planes = video.planes();
                    let pixel = |x: usize, y: usize| {
                        let i = (y * projection.width as usize + x) * 3;
                        [0, 1, 2].map(|channel| f64::from(image.as_rgb8()[i + channel]) / 255.0)
                    };
                    for y in 0..projection.height as usize {
                        for x in 0..projection.width as usize {
                            let [r, g, b] = pixel(x, y);
                            let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                            let expected = (16.0 + 219.0 * luma).round() as u8;
                            assert!(
                                planes[0].data[y * planes[0].stride + x].abs_diff(expected) <= 1
                            );
                        }
                    }
                    for y in 0..projection.height as usize / 2 {
                        for x in 0..projection.width as usize / 2 {
                            let mut mean = [0.0; 3];
                            for oy in 0..2 {
                                for ox in 0..2 {
                                    for (mean, value) in
                                        mean.iter_mut().zip(pixel(2 * x + ox, 2 * y + oy))
                                    {
                                        *mean += value * 0.25;
                                    }
                                }
                            }
                            let [r, g, b] = mean;
                            let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                            for (plane, component) in
                                [(1, (b - luma) / 1.8556), (2, (r - luma) / 1.5748)]
                            {
                                let expected =
                                    (128.0 + 224.0 * component).round().clamp(0.0, 255.0) as u8;
                                assert!(
                                    planes[plane].data[y * planes[plane].stride + x]
                                        .abs_diff(expected)
                                        <= 1
                                );
                            }
                        }
                    }
                    assert!(session
                        .converters
                        .iter()
                        .all(|converter| converter.scaler.is_none()));
                }
            }
        }
    }

    #[test]
    fn media_session_applies_the_selected_asset_to_images_and_video() {
        ffmpeg::init().unwrap();
        let calibration = crate::calibration::synthetic_dual_fisheye_calibration(32, 32).unwrap();
        let projection = EquirectangularProjection {
            width: 64,
            height: 32,
        };
        let mut session =
            StitchSession::try_open(BackendAttempt::Cpu, ProcessingBackend::Cpu, None).unwrap();
        let baseline = session
            .stitch(
                color_test_pair(),
                &calibration,
                projection,
                &FrameMotion::global(Orientation::IDENTITY).unwrap(),
                &AtomicBool::new(false),
                None,
            )
            .unwrap();
        let metadata = InsvMetadata {
            camera_name: Some("Insta360 X5".into()),
            recorded_color_mode: Some(RecordedColorMode::ILog),
            ..InsvMetadata::default()
        };
        let lut = resolve_color_lut(&metadata, ColorConversion::Auto)
            .unwrap()
            .unwrap();
        let mut expected = baseline.into_rgb8();
        lut.apply_rgb8(&mut expected).unwrap();
        assert!(expected
            .as_chunks::<3>()
            .0
            .iter()
            .any(|&pixel| pixel != [0, 0, 0] && pixel != [64, 96, 128]));
        session.set_color_lut(Some(lut));
        let image = session
            .stitch(
                color_test_pair(),
                &calibration,
                projection,
                &FrameMotion::global(Orientation::IDENTITY).unwrap(),
                &AtomicBool::new(false),
                None,
            )
            .unwrap();
        assert_eq!(image.as_rgb8(), expected);
        let video = session
            .stitch_video(
                color_test_pair(),
                &calibration,
                projection,
                &FrameMotion::global(Orientation::IDENTITY).unwrap(),
                &AtomicBool::new(false),
                None,
            )
            .unwrap();
        match video {
            StitchedVideoFrame::Rgb(frame) => assert_eq!(frame.as_rgb8(), expected),
            _ => panic!("CPU session returns RGB"),
        }
    }

    #[test]
    fn normalizes_and_deduplicates_index_selection() {
        let mut plan =
            SelectionPlan::new(&FrameSelection::Indices(vec![7, 2, 7])).expect("valid selection");
        assert!(plan.take_matches(1, |_| false).unwrap().is_empty());
        assert_eq!(plan.take_matches(2, |_| false).unwrap(), ["00000002"]);
        assert_eq!(plan.take_matches(7, |_| false).unwrap(), ["00000007"]);
        assert!(plan.is_complete());
    }

    #[test]
    fn timestamp_selection_uses_first_frame_at_or_after_each_target() {
        let mut plan = SelectionPlan::new(&FrameSelection::Timestamps(vec![
            Duration::from_micros(1_000),
            Duration::from_micros(1_500),
        ]))
        .expect("valid selection");
        assert!(plan
            .take_matches(0, |time| Duration::from_micros(999) < time)
            .unwrap()
            .is_empty());
        assert_eq!(
            plan.take_matches(1, |time| Duration::from_micros(2_000) < time)
                .unwrap(),
            ["0000000000001000", "0000000000001500"]
        );
    }

    #[test]
    fn sampled_ranges_do_not_accumulate_rounding_error() {
        let plan = SelectionPlan::new(&FrameSelection::SampledRange {
            start: Duration::from_secs(10),
            end: Duration::from_secs(3_610),
            frames_per_second_milli: 30_000,
        })
        .expect("one hour at 30 FPS");
        assert_eq!(plan.len(), 108_001);
        assert_eq!(plan.targets[1].output_key, 10_033_333);
        assert_eq!(plan.targets[2].output_key, 10_066_667);
        assert_eq!(plan.targets[108_000].output_key, 3_610_000_000);

        let fractional = SelectionPlan::new(&FrameSelection::SampledRange {
            start: Duration::ZERO,
            end: Duration::from_secs(1_000),
            frames_per_second_milli: 29_970,
        })
        .expect("fractional frame rate");
        assert_eq!(fractional.len(), 29_971);
        assert_eq!(fractional.targets[29_970].output_key, 1_000_000_000);
    }

    #[test]
    fn selections_reject_out_of_range_timestamps_and_excessive_counts() {
        for selection in [
            FrameSelection::Indices(vec![0; MAX_SELECTIONS + 1]),
            FrameSelection::Timestamps(vec![Duration::MAX; MAX_SELECTIONS + 1]),
        ] {
            let error = SelectionPlan::new(&selection).err().unwrap();
            assert!(error.to_string().contains("safety limit"));
        }
        assert!(
            SelectionPlan::new(&FrameSelection::Timestamps(vec![Duration::from_micros(
                i64::MAX as u64 + 1
            ),]))
            .is_err()
        );
        assert!(SelectionPlan::new(&FrameSelection::SampledRange {
            start: Duration::ZERO,
            end: Duration::from_secs(1_000_000),
            frames_per_second_milli: 30_000,
        })
        .is_err());
    }

    #[test]
    fn video_range_discards_preroll_stops_exclusively_and_rebases_first_frame() {
        let mut range = VideoRange::new(
            Some(Duration::from_secs(10)),
            Some(Duration::from_secs(2)),
            Some(Duration::from_secs(20)),
        )
        .expect("valid range");

        assert_eq!(range.seek_timestamp(), Some(10_000_000));
        assert_eq!(
            range.effective_duration(Some(Duration::from_secs(20))),
            Some(Duration::from_secs(2))
        );
        assert_eq!(
            range
                .classify(
                    FrameTimestamp::Pts(9_999_999),
                    |time| Duration::from_micros(9_999_999) < time
                )
                .unwrap(),
            VideoRangeDecision::Before
        );
        assert_eq!(
            range
                .classify(
                    FrameTimestamp::Pts(10_010_000),
                    |time| Duration::from_micros(10_010_000) < time
                )
                .unwrap(),
            VideoRangeDecision::Include(FrameTimestamp::Pts(0))
        );
        assert_eq!(
            range
                .classify(
                    FrameTimestamp::Pts(10_510_000),
                    |time| Duration::from_micros(10_510_000) < time
                )
                .unwrap(),
            VideoRangeDecision::Include(FrameTimestamp::Pts(500_000))
        );
        assert_eq!(
            range
                .classify(
                    FrameTimestamp::Pts(12_000_000),
                    |time| Duration::from_micros(12_000_000) < time
                )
                .unwrap(),
            VideoRangeDecision::End
        );
    }

    #[test]
    fn video_range_validates_empty_outside_and_timestampless_intervals() {
        assert!(
            VideoRange::new(None, Some(Duration::ZERO), Some(Duration::from_secs(10))).is_err()
        );
        assert!(VideoRange::new(
            Some(Duration::from_secs(10)),
            None,
            Some(Duration::from_secs(10))
        )
        .is_err());

        let mut range = VideoRange::new(
            Some(Duration::from_secs(1)),
            Some(Duration::from_secs(1)),
            None,
        )
        .expect("range without known source duration");
        assert!(range
            .classify(FrameTimestamp::Sequence(0), |_| false)
            .is_err());
    }

    #[test]
    fn backend_attempts_keep_explicit_requests_strict() {
        assert_eq!(
            backend_attempts(ProcessingBackend::Cpu),
            [BackendAttempt::Cpu]
        );
        assert_eq!(
            backend_attempts(ProcessingBackend::Gpu),
            [BackendAttempt::Gpu]
        );
        assert_eq!(
            backend_attempts(ProcessingBackend::Auto),
            [BackendAttempt::Gpu, BackendAttempt::Cpu]
        );
    }

    fn publish_test_image(path: &Path) -> Rollback {
        let parent = OutputDirectory::open_selected(path.parent().unwrap()).unwrap();
        let mut attempt = Rollback::for_directory(&parent);
        let panorama = PanoramaFrame::new(2, 1, vec![255, 0, 0, 0, 255, 0]).unwrap();
        write_image_atomically(
            &parent,
            path.file_name().unwrap(),
            &panorama,
            &ImageExportOptions::default(),
            &test_context(),
            &mut attempt,
        )
        .unwrap();
        attempt
    }

    #[test]
    fn failed_frame_attempt_removes_only_outputs_it_created() {
        let directory = tempfile::tempdir().expect("temp directory");
        let tracked = directory.path().join("tracked.png");
        let unrelated = directory.path().join("unrelated.png");
        std::fs::write(&unrelated, b"user").expect("unrelated output");

        let attempt = publish_test_image(&tracked);
        assert!(tracked.is_file());
        drop(attempt);
        assert!(!tracked.exists());
        assert_eq!(std::fs::read(unrelated).expect("unrelated file"), b"user");
    }

    #[test]
    fn failed_frame_attempt_preserves_a_replacement_at_the_same_path() {
        let directory = tempfile::tempdir().unwrap();
        let tracked = directory.path().join("tracked.png");
        let attempt = publish_test_image(&tracked);
        let original = tracked.metadata().unwrap();
        std::fs::rename(&tracked, directory.path().join("original.png")).unwrap();
        let replacement = vec![42; original.len() as usize];
        let mut file = File::create_new(&tracked).unwrap();
        file.write_all(&replacement).unwrap();
        file.set_modified(original.modified().unwrap()).unwrap();
        drop(file);
        drop(attempt);
        assert_eq!(std::fs::read(&tracked).unwrap(), replacement);
    }

    #[test]
    fn still_receipt_rejects_alias_edit_with_original_attributes() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("tracked.png");
        let attempt = publish_test_image(&path);
        let alias = root.path().join("alias");
        std::fs::hard_link(&path, &alias).unwrap();
        let modified = path.metadata().unwrap().modified().unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[0] ^= 1;
        std::fs::write(&alias, &bytes).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&alias)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert!(attempt.verify().is_err());
        drop(attempt);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn failed_frame_attempt_preserves_an_in_place_edit() {
        let directory = tempfile::tempdir().unwrap();
        let tracked = directory.path().join("tracked.png");
        let attempt = publish_test_image(&tracked);
        std::fs::write(&tracked, b"edited").unwrap();
        assert!(attempt.verify().is_err());
        drop(attempt);
        assert_eq!(std::fs::read(&tracked).unwrap(), b"edited");
    }

    #[test]
    fn frame_batch_rejects_a_replaced_directory_across_attempts() {
        let tmp = tempfile::tempdir().unwrap();
        let selected = tmp.path().join("images");
        let destination = DirectoryPlan::new(&selected).unwrap();
        assert!(!selected.exists());
        let parent = destination.prepare().unwrap();
        let tracked = parent.checked().unwrap().join("first.png");
        let attempt = publish_test_image(&tracked);
        let moved = tmp.path().join("moved");
        std::fs::rename(&selected, &moved).unwrap();
        std::fs::create_dir(&selected).unwrap();
        // Even the same inode can now belong to an unrelated folder.
        std::fs::hard_link(moved.join("first.png"), &tracked).unwrap();
        assert!(parent.checked().is_err());
        assert!(attempt.verify().is_err());
        assert!(destination.prepare().is_err());
        drop(attempt);
        assert!(tracked.is_file());
        assert!(moved.join("first.png").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn frame_batch_honors_a_selected_link_until_it_is_redirected() {
        let tmp = tempfile::tempdir().unwrap();
        let selected = tmp.path().join("selected");
        let images = tmp.path().join("images");
        std::fs::create_dir(&images).unwrap();
        std::os::unix::fs::symlink(&images, &selected).unwrap();
        let destination = DirectoryPlan::new(&selected).unwrap();
        let parent = destination.prepare().unwrap();
        assert_eq!(parent.checked().unwrap(), selected);
        let attempt = publish_test_image(&selected.join("first.png"));
        attempt.verify().unwrap();
        std::fs::remove_file(&selected).unwrap();
        std::os::unix::fs::symlink(tmp.path(), &selected).unwrap();
        assert!(parent.checked().is_err());
        assert!(attempt.verify().is_err());
        drop(attempt);
        assert!(images.join("first.png").is_file());
    }

    #[test]
    fn successful_frame_attempt_commits_tracked_outputs() {
        let directory = tempfile::tempdir().expect("temp directory");
        let tracked = directory.path().join("tracked.png");
        let attempt = publish_test_image(&tracked);
        let original = std::fs::read(&tracked).unwrap();
        attempt.prepare().unwrap().commit().unwrap();
        assert_eq!(std::fs::read(tracked).unwrap(), original);
    }

    #[test]
    fn decoded_frame_retains_plane_layout_and_color_metadata() {
        let mut frame = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::YUV420P, 64, 32);
        frame.set_color_range(ffmpeg::util::color::Range::MPEG);
        frame.set_color_space(ffmpeg::util::color::Space::BT709);
        frame.set_color_primaries(ffmpeg::util::color::Primaries::BT709);
        frame.set_color_transfer_characteristic(ffmpeg::util::color::TransferCharacteristic::BT709);

        let decoded = DecodedVideoFrame::new(frame);
        assert_eq!(decoded.format.pixel_format, ffmpeg::format::Pixel::YUV420P);
        assert_eq!((decoded.format.width, decoded.format.height), (64, 32));
        assert_eq!(decoded.format.planes.len(), 3);
        assert_eq!(decoded.format.planes[0].width, 64);
        assert_eq!(decoded.format.planes[0].height, 32);
        assert_eq!(decoded.format.planes[1].width, 32);
        assert_eq!(decoded.format.planes[1].height, 16);
        assert!(decoded.format.planes.iter().all(|plane| plane.stride > 0));
        assert_eq!(decoded.format.color.range, ffmpeg::util::color::Range::MPEG);
        assert_eq!(
            decoded.format.color.matrix,
            ffmpeg::util::color::Space::BT709
        );
        assert_eq!(
            decoded.format.color.primaries,
            ffmpeg::util::color::Primaries::BT709
        );
        assert_eq!(
            decoded.format.color.transfer,
            ffmpeg::util::color::TransferCharacteristic::BT709
        );
        decoded.validate_layout().expect("retained AVFrame layout");
    }

    #[test]
    fn atomic_png_write_leaves_only_the_committed_file() {
        let directory = tempfile::tempdir().expect("temp directory");
        let output = directory.path().join("frame.png");
        let panorama = PanoramaFrame::new(2, 1, vec![255, 0, 0, 0, 255, 0]).expect("panorama");

        let parent = OutputDirectory::open_selected(directory.path()).unwrap();
        let mut attempt = Rollback::for_directory(&parent);
        write_image_atomically(
            &parent,
            output.file_name().unwrap(),
            &panorama,
            &ImageExportOptions::default(),
            &test_context(),
            &mut attempt,
        )
        .expect("image output");
        attempt.prepare().unwrap().commit().unwrap();

        assert!(output.is_file());
        assert!(!temporary_output_path(&output).exists());
        let decoded = image::open(output).expect("decode output").to_rgb8();
        assert_eq!(decoded.as_raw(), panorama.as_rgb8());
    }

    #[test]
    fn atomic_publication_preserves_a_destination_created_while_encoding() {
        let directory = tempfile::tempdir().expect("temp directory");
        let output = directory.path().join("panorama.mp4");
        let staging = temporary_output_path(&output);
        let parent = OutputDirectory::open(directory.path()).unwrap();
        let mut file = create_output(&parent, output.file_name().unwrap()).unwrap();
        file.write_all(b"encoded video").unwrap();
        let guard = file.finish().unwrap();
        std::fs::write(&output, b"another export").expect("competing output");
        assert!(matches!(
            PublishedVideo::publish(guard, output.file_name().unwrap()),
            Err(Error::InvalidMedia(_))
        ));
        assert_eq!(
            std::fs::read(&output).expect("existing output"),
            b"another export"
        );
        assert!(!staging.exists());
    }

    #[test]
    fn atomic_publication_has_exactly_one_winner_for_concurrent_exports() {
        let directory = tempfile::tempdir().expect("temp directory");
        let output = directory.path().join("frame.png");
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let jobs = ["first", "second"].map(|name| {
                let output = &output;
                let barrier = &barrier;
                let directory = directory.path();
                scope.spawn(move || {
                    let parent = OutputDirectory::open(directory).unwrap();
                    let mut file = create_output(&parent, OsStr::new(name)).unwrap();
                    let bytes = name.as_bytes();
                    file.write_all(bytes).expect("complete image");
                    let guard = file.finish().unwrap();
                    barrier.wait();
                    PublishedVideo::publish(guard, output.file_name().unwrap()).map(|_| bytes)
                })
            });
            let mut winners = jobs
                .into_iter()
                .filter_map(|job| job.join().expect("export worker").ok());
            let winner = winners.next().expect("one publication succeeds");
            assert!(winners.next().is_none());
            assert_eq!(std::fs::read(&output).expect("published image"), winner);
        });
        assert_eq!(
            std::fs::read_dir(directory.path())
                .expect("directory")
                .count(),
            1
        );
    }

    #[test]
    fn cpu_media_converter_refuses_unsupported_color_matrices() {
        let mut frame = allocate_video_frame(ffmpeg::format::Pixel::YUV420P, 2, 2).unwrap();
        frame.set_color_space(ffmpeg::util::color::Space::BT2020CL);
        let decoded = DecodedVideoFrame::new(frame);
        assert!(matches!(
            RgbFrameConverter::default().convert(&decoded),
            Err(Error::MissingCapability(_))
        ));
    }

    #[test]
    fn hevc_encoder_priorities_preserve_acceleration_policy() {
        assert_eq!(
            hevc_encoder_priority(MediaAcceleration::Hardware),
            HARDWARE_HEVC_ENCODERS
        );
        assert_eq!(
            hevc_encoder_priority(MediaAcceleration::Software),
            SOFTWARE_HEVC_ENCODERS
        );

        let automatic = hevc_encoder_priority(MediaAcceleration::Auto);
        assert_eq!(
            &automatic[..HARDWARE_HEVC_ENCODERS.len()],
            HARDWARE_HEVC_ENCODERS
        );
        assert_eq!(
            &automatic[HARDWARE_HEVC_ENCODERS.len()..],
            SOFTWARE_HEVC_ENCODERS
        );
    }

    #[test]
    fn automatic_hevc_writer_selects_the_first_usable_acceleration() {
        ffmpeg::init().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("auto.mp4");
        let open = |acceleration| {
            HevcWriter::new(
                &output,
                128,
                64,
                30.0,
                80,
                HevcEncodingPolicy {
                    bit_depth: VideoBitDepth::Eight,
                    acceleration,
                    direct_bt709_yuv: false,
                    converted_rec709: false,
                },
            )
        };
        let expected = [MediaAcceleration::Hardware, MediaAcceleration::Software]
            .into_iter()
            .find_map(|acceleration| {
                open(acceleration)
                    .ok()
                    .map(|writer| writer.encoder_report.clone())
            });
        let mut writer = match open(MediaAcceleration::Auto) {
            Ok(writer) => writer,
            Err(Error::MissingCapability(_) | Error::Media(_)) if expected.is_none() => {
                assert!(!output.exists());
                return;
            }
            Err(error) => panic!("automatic encoder failed: {error}"),
        };
        if let Some(expected) = expected {
            assert_eq!(writer.encoder_report, expected);
        } else {
            // Auto can also use FFmpeg's default HEVC encoder on a custom build.
            assert_eq!(
                writer.encoder_report.name,
                ffmpeg::encoder::find(ffmpeg::codec::Id::HEVC)
                    .unwrap()
                    .name()
            );
        }
        let panorama = PanoramaFrame::new(128, 64, vec![96; 128 * 64 * RGB_CHANNELS]).unwrap();
        writer.write(&panorama, FrameTimestamp::Pts(0), 0).unwrap();
        writer.finish(&test_context()).unwrap();
        let mp4 = ffmpeg::format::input(&output).unwrap();
        let video = mp4.streams().best(ffmpeg::media::Type::Video).unwrap();
        assert_eq!(video.parameters().id(), ffmpeg::codec::Id::HEVC);
        assert_eq!(video.frames(), 1);
    }

    #[test]
    fn bitrate_quality_preserves_photogrammetry_detail_at_high_settings() {
        let low = quality_target_bitrate(1920, 960, 30_000.0 / 1_001.0, 50);
        let photogrammetry = quality_target_bitrate(1920, 960, 30_000.0 / 1_001.0, 85);
        let maximum = quality_target_bitrate(1920, 960, 30_000.0 / 1_001.0, 100);

        assert!(low < photogrammetry);
        assert!(photogrammetry < maximum);
        assert!((35_000_000..=36_500_000).contains(&photogrammetry));

        let full_resolution = quality_target_bitrate(5760, 2880, 30_000.0 / 1_001.0, 85);
        assert!((138_000_000..=141_000_000).contains(&full_resolution));
    }

    #[cfg(unix)]
    #[test]
    fn hevc_writer_uses_the_reserved_file_for_literal_paths() {
        #[cfg(target_os = "linux")]
        use std::os::unix::ffi::OsStrExt;

        ffmpeg::init().unwrap();
        if hevc_encoder_candidates(MediaAcceleration::Software).is_empty() {
            return;
        }
        const CHILD: &str = "INSTA360_RS_LITERAL_OUTPUT_CHILD";
        if std::env::var_os(CHILD).is_none() {
            // Isolate relative names without changing the other tests' working directory.
            let dir = tempfile::tempdir().unwrap();
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "media::pipeline_impl::tests::hevc_writer_uses_the_reserved_file_for_literal_paths",
                    "--nocapture",
                ])
                .current_dir(dir.path())
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert!(dir.path().join("file:clip.mp4").is_file());
            return;
        }

        let unrelated = temporary_output_path(Path::new("clip.mp4"));
        File::create_new(&unrelated)
            .unwrap()
            .write_all(b"untouched")
            .unwrap();
        let verify_output = |output: &Path| {
            let mut writer = HevcWriter::new(
                output,
                128,
                64,
                30.0,
                80,
                HevcEncodingPolicy {
                    bit_depth: VideoBitDepth::Eight,
                    acceleration: MediaAcceleration::Software,
                    direct_bt709_yuv: false,
                    converted_rec709: false,
                },
            )
            .unwrap();
            let panorama = PanoramaFrame::new(128, 64, vec![96; 128 * 64 * RGB_CHANNELS]).unwrap();
            writer.write(&panorama, FrameTimestamp::Pts(0), 0).unwrap();
            writer.finish(&test_context()).unwrap();
            assert_eq!(std::fs::read(&unrelated).unwrap().as_slice(), b"untouched");
            let mp4 = crate::stream::open_file(File::open(output).unwrap()).unwrap();
            assert_eq!(
                mp4.streams()
                    .best(ffmpeg::media::Type::Video)
                    .unwrap()
                    .frames(),
                1
            );
            assert!(!temporary_output_path(output).exists());
        };
        verify_output(Path::new("file:clip.mp4"));
        #[cfg(target_os = "linux")]
        verify_output(Path::new(std::ffi::OsStr::from_bytes(b"clip-\xff.mp4")));
    }

    #[cfg(unix)]
    #[test]
    fn image_export_preserves_replaced_staging_symlinks_to_the_original() {
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("frame.png");
        let staging = temporary_output_path(&output);
        let parent = OutputDirectory::open(directory.path()).unwrap();
        let mut file = create_output(&parent, output.file_name().unwrap()).unwrap();
        file.write_all(b"original").unwrap();
        let guard = file.finish().unwrap();
        let moved = directory.path().join("moved");
        std::fs::rename(&staging, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &staging).unwrap();

        let mut attempt = Rollback::for_directory(&parent);
        let result = attempt
            .publish(guard, output.file_name().unwrap())
            .map_err(|e| publication_error(&output, e));
        assert!(matches!(result, Err(Error::Media(_))));
        drop(attempt);
        assert!(!output.exists());
        assert_eq!(std::fs::read_link(&staging).unwrap(), moved);
        assert_eq!(std::fs::read(moved).unwrap(), b"original");
    }

    fn software_writer(output: &Path) -> HevcWriter {
        HevcWriter::new(
            output,
            128,
            64,
            30.0,
            80,
            HevcEncodingPolicy {
                bit_depth: VideoBitDepth::Eight,
                acceleration: MediaAcceleration::Software,
                direct_bt709_yuv: false,
                converted_rec709: false,
            },
        )
        .unwrap()
    }

    #[test]
    fn hevc_finish_requires_ffmpeg_to_release_the_seekable_writer() {
        ffmpeg::init().unwrap();
        if hevc_encoder_candidates(MediaAcceleration::Software).is_empty() {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("movie.mp4");
        let mut writer = software_writer(&output);
        let panorama = PanoramaFrame::new(128, 64, vec![96; 128 * 64 * RGB_CHANNELS]).unwrap();
        writer.write(&panorama, FrameTimestamp::Pts(0), 0).unwrap();

        // A real stream-derived handle keeps the output context and its stream
        // alive. A successful trailer alone is insufficient to publish.
        let parameters = writer
            .output
            .stream(writer.stream_index)
            .unwrap()
            .parameters();
        let result = writer.finish(&test_context());
        assert!(
            matches!(result, Err(Error::Io { ref source, .. }) if source.to_string().contains("still in use"))
        );
        assert!(!output.exists());
        drop(parameters);
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);

        let mut retry = software_writer(&output);
        retry.write(&panorama, FrameTimestamp::Pts(0), 0).unwrap();
        let published = retry.finish(&test_context()).unwrap();
        published.verify().unwrap();
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn hevc_writer_preserves_replaced_staging_files() {
        ffmpeg::init().unwrap();
        if hevc_encoder_candidates(MediaAcceleration::Software).is_empty() {
            return;
        }
        for finish in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let output = directory.path().join("movie.mp4");
            let mut writer = software_writer(&output);
            let panorama = PanoramaFrame::new(128, 64, vec![96; 128 * 64 * RGB_CHANNELS]).unwrap();
            writer.write(&panorama, FrameTimestamp::Pts(0), 0).unwrap();
            let staging = temporary_output_path(&output);
            std::fs::rename(&staging, directory.path().join("moved")).unwrap();
            std::fs::write(&staging, b"unrelated").unwrap();
            if finish {
                assert!(writer.finish(&test_context()).is_err());
            } else {
                drop(writer);
            }
            assert!(!output.exists());
            assert_eq!(std::fs::read(&staging).unwrap(), b"unrelated");
        }
    }

    #[test]
    fn hevc_writer_creates_an_atomic_mp4_when_an_encoder_is_available() {
        use ffmpeg::util::color::{Range, Space};

        ffmpeg::init().expect("FFmpeg initialization");
        if hevc_encoder_candidates(MediaAcceleration::Software).is_empty() {
            return;
        }
        let directory = tempfile::tempdir().expect("temp directory");
        // Saturated red in three input matrices. Output must be equally red after
        // decoding, independently of the separate transfer and primaries tags.
        let mut converter = RgbFrameConverter::default();
        for (matrix, range, planes, converted_rec709) in [
            (Space::SMPTE170M, Range::MPEG, [81, 90, 240], false),
            (Space::BT2020NCL, Range::JPEG, [67, 92, 255], false),
            (Space::BT709, Range::MPEG, [63, 102, 240], true),
        ] {
            let output = directory.path().join(format!("stitched-{matrix:?}.mp4"));
            let mut source = allocate_video_frame(ffmpeg::format::Pixel::YUV420P, 64, 32).unwrap();
            source.set_color_space(matrix);
            source.set_color_range(range);
            for (plane, level) in planes.into_iter().enumerate() {
                source.data_mut(plane).fill(level);
            }
            let rgb = converter.convert(&DecodedVideoFrame::new(source)).unwrap();
            let panorama = PanoramaFrame::new(64, 32, rgb.as_rgb8().to_vec()).unwrap();
            let context = test_context();
            let mut writer = HevcWriter::new(
                &output,
                64,
                32,
                30.0,
                80,
                HevcEncodingPolicy {
                    bit_depth: VideoBitDepth::Eight,
                    acceleration: MediaAcceleration::Software,
                    direct_bt709_yuv: false,
                    converted_rec709,
                },
            )
            .expect("HEVC writer");
            assert_eq!(
                writer.encoder.color_range(),
                ffmpeg::util::color::Range::MPEG
            );
            let expected_primaries = if converted_rec709 {
                ffmpeg::util::color::Primaries::BT709
            } else {
                ffmpeg::util::color::Primaries::Unspecified
            };
            let expected_transfer = if converted_rec709 {
                ffmpeg::util::color::TransferCharacteristic::BT709
            } else {
                ffmpeg::util::color::TransferCharacteristic::Unspecified
            };
            assert_eq!(writer.encoder.color_primaries(), expected_primaries);
            assert_eq!(
                writer.encoder.color_transfer_characteristic(),
                expected_transfer
            );
            for frame in 0..3 {
                writer
                    .write(&panorama, FrameTimestamp::Pts(frame * 33_333), frame as u64)
                    .expect("HEVC frame");
            }
            writer.finish(&context).expect("finish MP4");

            assert!(output.is_file());
            assert!(!temporary_output_path(&output).exists());
            let mut input = ffmpeg::format::input(&output).expect("open encoded MP4");
            let video = input
                .streams()
                .best(ffmpeg::media::Type::Video)
                .expect("video stream");
            assert_eq!(video.parameters().id(), ffmpeg::codec::Id::HEVC);
            let mut decoder = ffmpeg::codec::context::Context::from_parameters(video.parameters())
                .unwrap()
                .decoder()
                .video()
                .unwrap();
            assert_eq!(decoder.color_range(), ffmpeg::util::color::Range::MPEG);
            assert_eq!(decoder.color_primaries(), expected_primaries);
            assert_eq!(decoder.color_transfer_characteristic(), expected_transfer);
            let (_, packet) = input.packets().next().unwrap();
            decoder.send_packet(&packet).unwrap();
            decoder.send_eof().unwrap();
            let mut decoded = ffmpeg::frame::Video::empty();
            decoder.receive_frame(&mut decoded).unwrap();
            let recovered = converter.convert(&DecodedVideoFrame::new(decoded)).unwrap();
            let red = &recovered.as_rgb8()[..3];
            assert!(
                red[0] >= 248 && red[1] <= 7 && red[2] <= 7,
                "{matrix:?} {range:?} red became {red:?} under {:?}",
                decoder.color_space()
            );
            assert_eq!(decoder.color_space(), Space::BT709);
        }
    }
}
