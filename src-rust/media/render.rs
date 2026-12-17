//! Reusable, file-aware rendering without decoding, encoding or output ownership.

use std::sync::atomic::{AtomicBool, Ordering};

use ffmpeg::Rescale;
use serde::{Deserialize, Serialize};

use super::*;
use crate::optics::OpticalResolution;
use crate::paired::{DecodedLayout, FramePair};
use crate::{RecordingSequence, UnderwaterColorMode, UnderwaterColorOptions};

/// Native dimensions of one decoded lens, including packed-file separation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameDimensions {
    pub width: u32,
    pub height: u32,
}

impl FrameDimensions {
    fn validate(self) -> Result<Self> {
        let area = u64::from(self.width) * u64::from(self.height);
        if self.width == 0 || self.height == 0 || area > crate::stream::MAX_FRAME_PIXELS {
            return Err(Error::InvalidMedia(
                "frame dimensions exceed the bounded media limit".into(),
            ));
        }
        Ok(self)
    }

    /// Resolves an optional width without upscaling, rounding both dimensions down
    /// to even pixels while preserving the source aspect ratio. Zero dimensions
    /// and results outside the bounded media limit are rejected.
    pub fn scaled(self, width: Option<u32>) -> Result<Self> {
        self.validate()?;
        if width == Some(0) {
            return Err(Error::InvalidMedia("image width must be positive".into()));
        }
        let width = width.unwrap_or(self.width).min(self.width) & !1;
        let height =
            (u64::from(self.height) * u64::from(width) / u64::from(self.width)) as u32 & !1;
        Self { width, height }.validate()
    }

    fn panorama(self) -> Result<EquirectangularProjection> {
        EquirectangularProjection {
            width: self
                .width
                .checked_mul(2)
                .ok_or_else(|| Error::InvalidMedia("panorama width overflow".into()))?,
            height: self.width,
        }
        .validate()
    }
}

/// Inspects every chapter's declared decoded layout without loading models or motion.
/// Decoder viability and processing capabilities are checked separately by preflight.
pub fn inspect_frame_dimensions(sequence: &RecordingSequence) -> Result<Vec<FrameDimensions>> {
    if sequence.chapters.is_empty() {
        return Err(Error::InvalidMedia("recording sequence is empty".into()));
    }
    sequence
        .chapters
        .iter()
        .map(|chapter| {
            let layout = DecodedLayout::inspect(chapter)?;
            FrameDimensions {
                width: layout.lens_width(chapter),
                height: chapter.inspection.video_tracks[0].height,
            }
            .validate()
        })
        .collect()
}

/// Effective preparation for one chapter and output projection.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrameRenderInfo {
    pub projection: EquirectangularProjection,
    pub optics: Option<OpticalResolution>,
    pub calibration: FrameCalibrationInfo,
    pub warnings: Vec<String>,
}

/// Provenance copied from the actual resolved geometry, without exporting raw offsets.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrameCalibrationInfo {
    pub camera_model: Option<crate::CameraModel>,
    pub offset_version: u8,
    pub offset_source: OffsetSource,
    pub profile_name: Option<String>,
    pub polynomial_projection: [Option<crate::NormalizedPolynomialProjection>; 2],
}

impl From<&ResolvedCalibration> for FrameCalibrationInfo {
    fn from(calibration: &ResolvedCalibration) -> Self {
        Self {
            camera_model: calibration.camera_model.clone(),
            offset_version: calibration.offset_version,
            offset_source: calibration.offset_source,
            profile_name: calibration.profile_name.clone(),
            polynomial_projection: calibration
                .lenses
                .each_ref()
                .map(|lens| lens.polynomial_projection),
        }
    }
}

/// An owned RGB panorama from the exact borrowed input pair.
pub struct RenderedFrame {
    pub frame: PanoramaFrame,
    pub info: FrameRenderInfo,
    pub backend: BackendReport,
    /// Reusable exact-pair geometry for full-resolution Save; absent for fixed stitching.
    pub stitch_plan: Option<Arc<FrameStitchPlan>>,
}

/// Immutable seam geometry bound to one exact recording pair and processing recipe.
/// Retaining this small plan does not retain an additional decoded image.
pub struct FrameStitchPlan {
    identity: crate::FramePairIdentity,
    inputs: Arc<[crate::InputSet]>,
    config: StitchConfig,
    prepared: Arc<PreparedStitchPlan>,
}

fn plan_config(config: &StitchConfig) -> StitchConfig {
    let mut config = config.clone();
    config.projection = None;
    config.backend = ProcessingBackend::Auto;
    config
}

impl FrameStitchPlan {
    /// Effective algorithm used to prepare this frame's correction field.
    pub fn mode(&self) -> crate::SeamMode {
        self.prepared.mode()
    }

    /// Fraction of the bounded overlap analysis field carrying a trusted correction.
    /// This describes solver confidence, not independent physical-scene accuracy.
    pub fn confidence_coverage(&self) -> f64 {
        self.prepared.confidence_coverage()
    }

    fn matches(&self, pair: &FramePair, recording: &PreparedRecording) -> bool {
        self.identity == pair.identity()
            && self.config == plan_config(&recording.config)
            && self.inputs.len() == recording.sequence.chapters.len()
            && self
                .inputs
                .iter()
                .zip(&recording.sequence.chapters)
                .all(|(inputs, chapter)| inputs.same_sources(&chapter.inputs))
    }
}

pub(super) struct PreparedChapter {
    pub(super) index: usize,
    pub(super) calibration: ResolvedCalibration,
    pub(super) stabilizer: Option<FileStabilizer>,
    pub(super) color_lut: Option<Arc<CubeLut>>,
}

/// Retain resolved optics across seeks, but only the active chapter's motion
/// history. Backward seeks replay motion preparation for direction lock.
pub(super) struct PreparedRecording {
    sequence: RecordingSequence,
    config: StitchConfig,
    current: Option<PreparedChapter>,
    calibrations: Vec<Option<Box<ResolvedCalibration>>>,
    motion_range: MotionSelection,
}

impl PreparedRecording {
    pub(super) fn new(sequence: RecordingSequence, config: StitchConfig) -> Self {
        Self {
            calibrations: vec![None; sequence.chapters.len()],
            sequence,
            config,
            current: None,
            motion_range: MotionSelection::Recording,
        }
    }

    pub(super) fn calibration(
        &mut self,
        index: usize,
        cancel: &AtomicBool,
    ) -> Result<&ResolvedCalibration> {
        check_cancel(cancel)?;
        let slot = self
            .calibrations
            .get_mut(index)
            .ok_or_else(|| Error::InvalidMedia("chapter is outside the recording".into()))?;
        if slot.is_none() {
            let chapter = &self.sequence.chapters[index];
            validate_source_color(chapter)?;
            let calibration = resolve_chapter_calibration(chapter, &self.config, cancel)?;
            calibration.validate_for_stitching()?;
            *slot = Some(Box::new(calibration));
        }
        Ok(slot.as_deref().expect("calibration prepared"))
    }

    pub(super) fn set_motion_selection(&mut self, selection: MotionSelection) -> bool {
        if self.motion_range == selection
            || (self.config.stabilization == crate::Stabilization::Off
                && !matches!(selection, MotionSelection::Trim { .. }))
        {
            return false;
        }
        self.current = None;
        self.motion_range = selection;
        true
    }

    pub(super) fn prepare(
        &mut self,
        index: usize,
        cancel: &AtomicBool,
    ) -> Result<&PreparedChapter> {
        self.prepare_with(index, cancel, |_| {})
    }

    pub(super) fn prepare_with(
        &mut self,
        index: usize,
        cancel: &AtomicBool,
        mut prepared: impl FnMut(&PreparedChapter),
    ) -> Result<&PreparedChapter> {
        check_cancel(cancel)?;
        if index >= self.sequence.chapters.len() {
            return Err(Error::InvalidMedia(
                "pair chapter is outside the recording".into(),
            ));
        }
        if self
            .current
            .as_ref()
            .is_some_and(|current| current.index > index)
        {
            self.current = None;
        }
        let start = self.current.as_ref().map_or(0, |current| current.index + 1);
        for current_index in start..=index {
            let calibration = self.calibration(current_index, cancel)?.clone();
            let chapter = &self.sequence.chapters[current_index];
            let color_lut =
                resolve_color_lut(&chapter.inspection.metadata, self.config.color_conversion)?;
            let file = chapter.inputs.open_file(0)?;
            let mut reader = crate::InsvReader::new(file)?;
            let stabilizer = FileStabilizer::from_reader_selected(
                &mut reader,
                &chapter.inspection,
                &self.config,
                self.current
                    .as_ref()
                    .and_then(|previous| previous.stabilizer.as_ref()),
                self.motion_range.for_chapter(&self.sequence, current_index),
                self.sequence.chapters.len() == 1,
            )?;
            check_cancel(cancel)?;
            let current = PreparedChapter {
                index: current_index,
                calibration,
                stabilizer,
                color_lut,
            };
            prepared(&current);
            self.current = Some(current);
        }
        Ok(self.current.as_ref().expect("requested chapter prepared"))
    }
}

/// Prepared recording renderer for exact frames supplied by a paired reader.
///
/// No files are written and no frames are decoded or re-seeked here. Keep the
/// session on its owning processing thread; scalers and GPU resources are reused.
/// Still rendering resets color history; continuous preview rendering retains
/// timestamp-aware history. File motion preserves preceding chapter continuity. Resolution-reduced previews may differ
/// photometrically from full-size stills and continuous video.
pub struct RecordingFrameRenderer {
    prepared: PreparedRecording,
    // Share the inspected source identities across all retained preview frames.
    plan_inputs: Arc<[crate::InputSet]>,
    dimensions: Vec<FrameDimensions>,
    stitcher: StitchSession,
    enhancements: enhancements::Enhancements,
    underwater: underwater_color::UnderwaterProcessor,
    frame_rate: Option<f64>,
    continuous: ContinuousFrameState,
    retained_stitch_plan: Option<Arc<FrameStitchPlan>>,
}

impl RecordingFrameRenderer {
    /// Restricts the required X4 motion coverage to an inclusive, recording-relative
    /// source interval. Whole-sequence preflight otherwise requires uninterrupted IMU.
    pub fn set_motion_range(&mut self, start: Duration, end: Duration) {
        self.select_motion(MotionSelection::Inclusive { start, end });
    }

    /// Qualify the exact pair without going through a rounded preview timestamp.
    pub fn set_motion_frame(&mut self, identity: crate::FramePairIdentity) -> Result<()> {
        identity.validate(&self.prepared.sequence)?;
        self.select_motion(MotionSelection::Frame(identity));
        Ok(())
    }

    pub(super) fn select_motion(&mut self, selection: MotionSelection) {
        if self.prepared.set_motion_selection(selection) {
            self.retained_stitch_plan = None;
        }
    }

    pub fn new(sequence: RecordingSequence, config: StitchConfig) -> Result<Self> {
        let (events, _) = crossbeam_channel::bounded(1);
        let context = ExportContext {
            cancel: Arc::new(AtomicBool::new(false)),
            events,
            warnings: Default::default(),
        };
        let requested = config.backend;
        Self::for_attempt(sequence, config, requested, None, &context)
    }

    pub(super) fn for_attempt(
        sequence: RecordingSequence,
        config: StitchConfig,
        requested: ProcessingBackend,
        fallback: Option<GpuFailure>,
        context: &ExportContext,
    ) -> Result<Self> {
        Self::build(sequence, config, |backend| {
            StitchSession::select(backend, requested, fallback, context)
        })
    }

    /// Opens a strict GPU renderer and requests optional pass timestamps for diagnostics.
    /// Rendering remains available if the adapter lacks timestamp queries.
    #[cfg(feature = "gpu")]
    pub fn new_with_gpu_timing(sequence: RecordingSequence, config: StitchConfig) -> Result<Self> {
        Self::build(sequence, config, |backend| {
            if backend != ProcessingBackend::Gpu {
                return Err(Error::InvalidMedia(
                    "GPU timing requires the explicit GPU backend".into(),
                ));
            }
            Ok(StitchSession::from_gpu(
                crate::gpu::GpuStitcher::open(true)?,
                backend,
            ))
        })
    }

    /// Timings for the last successful stitch, when requested and supported.
    #[cfg(feature = "gpu")]
    pub fn gpu_timings(&self) -> Option<crate::gpu::GpuPassTimings> {
        match &self.stitcher.renderer {
            SessionRenderer::Gpu(gpu) => gpu.timings(),
            SessionRenderer::Cpu(_) => None,
        }
    }

    fn build(
        sequence: RecordingSequence,
        config: StitchConfig,
        open: impl FnOnce(ProcessingBackend) -> Result<StitchSession>,
    ) -> Result<Self> {
        config.stabilization.validate_capabilities()?;
        config.seam_mode.validate_for(&sequence)?;
        let dimensions = inspect_frame_dimensions(&sequence)?;
        if let Some(projection) = config.projection {
            validate_projection(projection)?;
        }
        let frame_rate = sequence.chapters[0].inspection.fps;
        let underwater =
            underwater_color::UnderwaterProcessor::new(config.underwater_color, frame_rate)?;
        let mut stitcher = open(config.backend)?;
        stitcher.configure_seam(&config)?;
        Ok(Self {
            enhancements: enhancements::Enhancements::new(&config)?,
            plan_inputs: sequence
                .chapters
                .iter()
                .map(|chapter| chapter.inputs.clone())
                .collect(),
            prepared: PreparedRecording::new(sequence, config),
            dimensions,
            stitcher,
            underwater,
            frame_rate,
            continuous: ContinuousFrameState::default(),
            retained_stitch_plan: None,
        })
    }

    /// Validates all chapters, motion, requested backend, dimensions and required
    /// color resources without opening an encoder or creating an output file.
    pub fn preflight(
        sequence: &RecordingSequence,
        config: &StitchConfig,
        projection: Option<EquirectangularProjection>,
        cancel: &AtomicBool,
    ) -> Result<Vec<FrameRenderInfo>> {
        check_cancel(cancel)?;
        Self::new(sequence.clone(), config.clone())?.prepare_all(projection, cancel)
    }

    /// Validates every chapter and retains this session's prepared backend and
    /// color resources for rendering. Only the final chapter's motion is retained;
    /// an earlier render replays preceding metadata with bounded memory. Resources
    /// are reused while output dimensions and source frame rate remain unchanged.
    /// A failure or cancellation permits retrying this same session.
    pub fn prepare_all(
        &mut self,
        projection: Option<EquirectangularProjection>,
        cancel: &AtomicBool,
    ) -> Result<Vec<FrameRenderInfo>> {
        check_cancel(cancel)?;
        let mut reports = Vec::with_capacity(self.prepared.sequence.chapters.len());
        for index in 0..self.prepared.sequence.chapters.len() {
            check_cancel(cancel)?;
            let chapter = &self.prepared.sequence.chapters[index];
            crate::PairedReader::validate_chapter(chapter)?;
            let projection = projection
                .or(self.prepared.config.projection)
                .map(Ok)
                .unwrap_or_else(|| self.dimensions[index].panorama())?;
            reports.push(self.prepare(index, projection, cancel)?);
        }
        check_cancel(cancel)?;
        Ok(reports)
    }

    pub(super) fn prepare(
        &mut self,
        index: usize,
        projection: EquirectangularProjection,
        cancel: &AtomicBool,
    ) -> Result<FrameRenderInfo> {
        validate_projection(projection)?;
        let frame_rate = self
            .prepared
            .sequence
            .chapters
            .get(index)
            .ok_or_else(|| Error::InvalidMedia("pair chapter is outside the recording".into()))?
            .inspection
            .fps;
        if frame_rate != self.frame_rate {
            self.underwater = underwater_color::UnderwaterProcessor::new(
                self.prepared.config.underwater_color,
                frame_rate,
            )?;
            self.frame_rate = frame_rate;
        }
        // Verify resources before allocating panorama-sized rendering buffers.
        self.underwater
            .prepare(projection.width, projection.height)?;
        let mut warnings = self.prepared.sequence.warnings.clone();
        let current = self.prepared.prepare(index, cancel)?;
        self.stitcher.set_color_lut(current.color_lut.clone());
        if let Some(stabilizer) = &current.stabilizer {
            warnings.extend(stabilizer.warnings().iter().cloned());
        }
        warnings.sort();
        warnings.dedup();
        Ok(FrameRenderInfo {
            projection,
            optics: current.calibration.optical_resolution.clone(),
            calibration: (&current.calibration).into(),
            warnings,
        })
    }

    pub(super) fn report(&self) -> &BackendReport {
        &self.stitcher.report
    }

    pub(super) fn emit_preparation(&self, context: &ExportContext) {
        if let Some(stabilizer) = self
            .prepared
            .current
            .as_ref()
            .and_then(|chapter| chapter.stabilizer.as_ref())
        {
            context.emit(ExportEvent::StabilizationPrepared(stabilizer.diagnostics()));
            for warning in stabilizer.warnings() {
                context.emit(ExportEvent::Warning(warning.clone()));
            }
        }
    }

    /// Renders one unpublished still. Auto retries only typed GPU failures on
    /// CPU; explicit GPU remains strict. The borrowed source is never modified.
    pub fn render(
        &mut self,
        pair: &FramePair,
        projection: EquirectangularProjection,
        cancel: &AtomicBool,
    ) -> Result<RenderedFrame> {
        self.reset_continuous();
        self.render_with_fallback(pair, projection, cancel, false)
    }

    /// Reuses a displayed pair's exact seam field at a new output resolution.
    /// A different source, timestamp or processing recipe is rejected before rendering.
    pub fn render_with_stitch_plan(
        &mut self,
        pair: &FramePair,
        projection: EquirectangularProjection,
        plan: Arc<FrameStitchPlan>,
        cancel: &AtomicBool,
    ) -> Result<RenderedFrame> {
        if !plan.matches(pair, &self.prepared) {
            return Err(Error::InvalidMedia(
                "retained stitching plan does not match the source pair or processing recipe"
                    .into(),
            ));
        }
        self.retained_stitch_plan = Some(plan);
        let result = self.render(pair, projection, cancel);
        self.retained_stitch_plan = None;
        self.stitcher.retained_plan = None;
        result
    }

    /// Renders a sequential preview frame with PTS-aware restoration history.
    /// Call `reset_continuous` on seeks or source discontinuities. Chapter/size
    /// changes and non-increasing PTS reset automatically. Dropped preview
    /// frames advance restoration timing without processing missing images.
    pub fn render_continuous(
        &mut self,
        pair: &FramePair,
        projection: EquirectangularProjection,
        cancel: &AtomicBool,
    ) -> Result<RenderedFrame> {
        let result = self.render_with_fallback(pair, projection, cancel, true);
        if result.is_err() {
            self.reset_continuous();
        }
        result
    }

    /// Clears preview color history without discarding models or GPU resources.
    pub fn reset_continuous(&mut self) {
        self.continuous = ContinuousFrameState::default();
        self.underwater.reset();
        self.enhancements.reset();
    }

    fn render_with_fallback(
        &mut self,
        pair: &FramePair,
        projection: EquirectangularProjection,
        cancel: &AtomicBool,
        continuous: bool,
    ) -> Result<RenderedFrame> {
        match self.render_frame(pair, projection, cancel, continuous) {
            Err(error) if self.prepared.config.backend == ProcessingBackend::Auto => {
                let failure = take_gpu_failure(error)?;
                check_cancel(cancel)?;
                self.stitcher.retry_on_cpu(failure);
                self.reset_continuous();
                self.render_frame(pair, projection, cancel, continuous)
            }
            result => result,
        }
    }

    /// Does not retry a failed frame. Batch callers can roll back owned outputs
    /// and restart the complete attempt on CPU after a typed GPU failure.
    pub fn render_strict(
        &mut self,
        pair: &FramePair,
        projection: EquirectangularProjection,
        cancel: &AtomicBool,
    ) -> Result<RenderedFrame> {
        self.reset_continuous();
        self.render_frame(pair, projection, cancel, false)
    }

    fn render_frame(
        &mut self,
        pair: &FramePair,
        projection: EquirectangularProjection,
        cancel: &AtomicBool,
        continuous: bool,
    ) -> Result<RenderedFrame> {
        check_cancel(cancel)?;
        validate_pair(pair, &self.dimensions, &self.prepared.sequence)?;
        let info = self.prepare(pair.chapter_index, projection, cancel)?;
        let current = self.prepared.current.as_ref().expect("prepared above");
        let motion = stitch_motion(
            current.stabilizer.as_ref(),
            FrameTimestamp::Pts(pair.source_timestamp_micros),
        )?;
        self.stitcher.retained_plan = self
            .retained_stitch_plan
            .as_ref()
            .map(|plan| Arc::clone(&plan.prepared));
        let size = FrameDimensions {
            width: projection.width,
            height: projection.height,
        };
        if !continuous || self.continuous.starts_new_sequence(pair, size) {
            self.underwater.reset();
            self.enhancements.reset();
        }
        self.stitcher.planner.set_interactive(continuous);
        let panorama = self.stitcher.stitch(
            native_pair(pair),
            &current.calibration,
            projection,
            &motion,
            cancel,
            Some(self.underwater.frame(pair.timestamp_micros, continuous)),
        )?;
        check_cancel(cancel)?;
        let panorama = self.enhancements.process(panorama, pair.timestamp_micros)?;
        let stitch_plan = self.retained_stitch_plan.clone().or_else(|| {
            self.stitcher.current_plan.as_ref().map(|prepared| {
                Arc::new(FrameStitchPlan {
                    identity: pair.identity(),
                    inputs: Arc::clone(&self.plan_inputs),
                    config: plan_config(&self.prepared.config),
                    prepared: Arc::clone(prepared),
                })
            })
        });
        check_cancel(cancel)?;
        if continuous {
            self.continuous.accept(pair, size);
        }
        Ok(RenderedFrame {
            frame: panorama,
            info,
            backend: self.stitcher.report.clone(),
            stitch_plan,
        })
    }
}

/// Color-only native lens processing, independent of optical calibration/motion.
/// Resizes without upscaling, converts declared source matrix/range to packed
/// RGB8 and applies I-Log then underwater restoration. Independent stills reset
/// each lens image; continuous previews retain separate histories.
pub struct NativeColorProcessor {
    sequence: RecordingSequence,
    dimensions: Vec<FrameDimensions>,
    conversion: ColorConversion,
    options: UnderwaterColorOptions,
    current: Option<usize>,
    lut: Option<Arc<CubeLut>>,
    converters: [RgbFrameConverter; 2],
    underwater: underwater_color::UnderwaterProcessor,
    frame_rate: Option<f64>,
    continuous_underwater: Option<underwater_color::UnderwaterProcessor>,
    continuous: ContinuousFrameState,
}

impl NativeColorProcessor {
    pub fn new(
        sequence: RecordingSequence,
        conversion: ColorConversion,
        options: UnderwaterColorOptions,
    ) -> Result<Self> {
        let dimensions = inspect_frame_dimensions(&sequence)?;
        let frame_rate = sequence.chapters[0].inspection.fps;
        let underwater = underwater_color::UnderwaterProcessor::new(options, frame_rate)?;
        Ok(Self {
            sequence,
            dimensions,
            conversion,
            options,
            current: None,
            lut: None,
            converters: [RgbFrameConverter::default(), RgbFrameConverter::default()],
            underwater,
            frame_rate,
            continuous_underwater: None,
            continuous: ContinuousFrameState::default(),
        })
    }

    /// True only when a LUT actually resolves or restoration is enabled. An
    /// application may retain its direct native encoder path when this is false.
    pub fn requires_processing(&mut self, chapter_index: usize) -> Result<bool> {
        if self.current != Some(chapter_index) {
            let chapter = self.sequence.chapters.get(chapter_index).ok_or_else(|| {
                Error::InvalidMedia("pair chapter is outside the recording".into())
            })?;
            let lut = resolve_color_lut(&chapter.inspection.metadata, self.conversion)?;
            if lut.is_some() || self.options.mode != UnderwaterColorMode::Off {
                validate_source_color(chapter)?;
            }
            if chapter.inspection.fps != self.frame_rate {
                self.underwater = underwater_color::UnderwaterProcessor::new(
                    self.options,
                    chapter.inspection.fps,
                )?;
                self.frame_rate = chapter.inspection.fps;
                self.continuous_underwater = None;
                self.continuous = ContinuousFrameState::default();
            }
            self.lut = lut;
            self.current = Some(chapter_index);
        }
        Ok(self.lut.is_some() || self.options.mode != UnderwaterColorMode::Off)
    }

    /// Validates every chapter and selected output size, including complete color
    /// resources. No camera calibration, motion profile or video encoder is needed.
    pub fn preflight(
        &mut self,
        width: Option<u32>,
        cancel: &AtomicBool,
    ) -> Result<Vec<FrameDimensions>> {
        let mut dimensions = Vec::with_capacity(self.dimensions.len());
        for index in 0..self.dimensions.len() {
            check_cancel(cancel)?;
            crate::PairedReader::validate_chapter(&self.sequence.chapters[index])?;
            self.requires_processing(index)?;
            let size = self.dimensions[index].scaled(width)?;
            self.underwater.prepare(size.width, size.height)?;
            dimensions.push(size);
        }
        check_cancel(cancel)?;
        Ok(dimensions)
    }

    pub fn process(
        &mut self,
        pair: &FramePair,
        width: Option<u32>,
        cancel: &AtomicBool,
    ) -> Result<[LensFrame; 2]> {
        self.reset_continuous();
        self.process_frame(pair, width, cancel, false)
    }

    /// Processes a sequential preview pair with independent lens history and
    /// source-PTS-aware restoration timing. Does not change still/export mode.
    pub fn process_continuous(
        &mut self,
        pair: &FramePair,
        width: Option<u32>,
        cancel: &AtomicBool,
    ) -> Result<[LensFrame; 2]> {
        let result = self.process_frame(pair, width, cancel, true);
        if result.is_err() {
            self.reset_continuous();
        }
        result
    }

    /// Clears both lens histories on seeks while retaining prepared resources.
    pub fn reset_continuous(&mut self) {
        self.continuous = ContinuousFrameState::default();
        self.underwater.reset();
        if let Some(processor) = &mut self.continuous_underwater {
            processor.reset();
        }
    }

    fn process_frame(
        &mut self,
        pair: &FramePair,
        width: Option<u32>,
        cancel: &AtomicBool,
        continuous: bool,
    ) -> Result<[LensFrame; 2]> {
        check_cancel(cancel)?;
        validate_pair(pair, &self.dimensions, &self.sequence)?;
        let processing = self.requires_processing(pair.chapter_index)?;
        let size = self.dimensions[pair.chapter_index].scaled(width)?;
        if continuous {
            if self.continuous.starts_new_sequence(pair, size) {
                self.reset_continuous();
            }
            if self.continuous_underwater.is_none() {
                self.continuous_underwater = Some(underwater_color::UnderwaterProcessor::new(
                    self.options,
                    self.frame_rate,
                )?);
            }
        }
        let mut lenses = Vec::with_capacity(2);
        for (index, source) in [&pair.a, &pair.b].into_iter().enumerate() {
            check_cancel(cancel)?;
            if processing {
                validate_transfer(source.color_transfer_characteristic())?;
            }
            let frame = self.converters[index].convert_scaled(
                &DecodedVideoFrame::borrow(source),
                size.width,
                size.height,
            )?;
            let mut rgb = frame.into_rgb8();
            if let Some(lut) = &self.lut {
                lut.apply_rgb8(&mut rgb)?;
            }
            if continuous {
                let processor = if index == 0 {
                    &mut self.underwater
                } else {
                    self.continuous_underwater
                        .as_mut()
                        .expect("second lens processor prepared")
                };
                processor.process_rgb8_continuous(
                    &mut rgb,
                    size.width,
                    size.height,
                    pair.timestamp_micros,
                )?;
            } else {
                self.underwater.reset();
                self.underwater.process_rgb8(
                    &mut rgb,
                    size.width,
                    size.height,
                    pair.timestamp_micros,
                )?;
            }
            lenses.push(LensFrame::new(size.width, size.height, rgb)?);
        }
        check_cancel(cancel)?;
        if continuous {
            self.continuous.accept(pair, size);
        }
        Ok(lenses
            .try_into()
            .unwrap_or_else(|_| unreachable!("two lenses processed")))
    }
}

#[derive(Default)]
struct ContinuousFrameState(Option<(usize, i64, FrameDimensions)>);

impl ContinuousFrameState {
    fn starts_new_sequence(&self, pair: &FramePair, dimensions: FrameDimensions) -> bool {
        self.0.is_none_or(|(chapter, pts, size)| {
            chapter != pair.chapter_index || pair.timestamp_micros <= pts || size != dimensions
        })
    }

    fn accept(&mut self, pair: &FramePair, dimensions: FrameDimensions) {
        self.0 = Some((pair.chapter_index, pair.timestamp_micros, dimensions));
    }
}

fn validate_projection(projection: EquirectangularProjection) -> Result<()> {
    projection.validate()?;
    FrameDimensions {
        width: projection.width,
        height: projection.height,
    }
    .validate()?;
    Ok(())
}

fn validate_pair(
    pair: &FramePair,
    dimensions: &[FrameDimensions],
    sequence: &RecordingSequence,
) -> Result<()> {
    let dimensions = dimensions
        .get(pair.chapter_index)
        .ok_or_else(|| Error::InvalidMedia("pair chapter is outside the recording".into()))?;
    let chapter = sequence
        .chapters
        .get(pair.chapter_index)
        .ok_or_else(|| Error::InvalidMedia("pair chapter is outside the recording".into()))?;
    let start = chapter.timeline_start.as_micros();
    let end = start + chapter.duration.as_micros();
    if pair.timestamp_micros < 0
        || (pair.timestamp_micros as u128) < start
        || (pair.timestamp_micros as u128) >= end
    {
        return Err(Error::InvalidMedia(
            "pair recording timestamp is outside its chapter".into(),
        ));
    }
    for (frame, pts) in [(&pair.a, pair.a_pts), (&pair.b, pair.b_pts)] {
        if frame.pts() != Some(pts) {
            return Err(Error::InvalidMedia(
                "native frame PTS disagrees with the pair identity".into(),
            ));
        }
        if (frame.width(), frame.height()) != (dimensions.width, dimensions.height) {
            return Err(Error::InvalidMedia(
                "pair dimensions differ from the recording chapter".into(),
            ));
        }
    }
    pair.identity().validate(sequence)?;
    if pair.a_pts.rescale(pair.a_time_base, (1, 1_000_000)) != pair.source_timestamp_micros {
        return Err(Error::InvalidMedia(
            "pair timestamps do not describe one simultaneous source frame".into(),
        ));
    }
    Ok(())
}

pub(super) fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}
