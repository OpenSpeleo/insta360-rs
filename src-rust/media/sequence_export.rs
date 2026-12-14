//! One renderer and muxer for available, validated camera recording chapters.

use super::*;
use crate::media::VideoPreflight;
use crate::paired::{DecodedLayout, PairedReader};
use crate::{RecordingSequence, Stabilization};

pub(in crate::media) fn preflight_video(
    sequence: &RecordingSequence,
    config: &StitchConfig,
    options: &VideoExportOptions,
    cancel: &AtomicBool,
) -> Result<VideoPreflight> {
    let mut preparation = render::PreparedRecording::new(sequence.clone(), config.clone());
    let mut report = inspect_video(sequence, config, options, &mut preparation, cancel)?;
    enhancements::Enhancements::new(config)?;
    if options.start.is_some() || options.duration.is_some() {
        let start = options.start.unwrap_or_default();
        let end = start + report.duration;
        preparation.set_motion_selection(MotionSelection::Trim { start, end });
    }
    for index in 0..sequence.chapters.len() {
        let current = preparation.prepare(index, cancel)?;
        if let Some(stabilizer) = &current.stabilizer {
            report
                .warnings
                .extend(stabilizer.warnings().iter().cloned());
        }
    }
    report.warnings.sort();
    report.warnings.dedup();
    Ok(report)
}

fn inspect_video(
    sequence: &RecordingSequence,
    config: &StitchConfig,
    options: &VideoExportOptions,
    preparation: &mut render::PreparedRecording,
    cancel: &AtomicBool,
) -> Result<VideoPreflight> {
    config.seam_mode.validate_for(sequence)?;
    config.underwater_color.validate_capabilities()?;
    let first = sequence
        .chapters
        .first()
        .ok_or_else(|| Error::InvalidMedia("recording sequence is empty".into()))?;
    if !(1..=100).contains(&options.quality) {
        return Err(Error::InvalidMedia(
            "HEVC quality must be between 1 and 100".into(),
        ));
    }
    if config.stabilization == Stabilization::Off
        && config.rolling_shutter == crate::RollingShutterCorrection::Required
    {
        return Err(Error::InvalidMedia(
            "required rolling-shutter correction conflicts with disabled stabilization".into(),
        ));
    }
    let first_width = DecodedLayout::inspect(first)?.lens_width(first);
    let projection = options
        .projection
        .or(config.projection)
        .unwrap_or(crate::EquirectangularProjection {
            width: first_width
                .checked_mul(2)
                .ok_or_else(|| Error::InvalidMedia("projection width overflow".into()))?,
            height: first_width,
        })
        .validate()?;
    if projection.width % 2 != 0 || projection.height % 2 != 0 {
        return Err(Error::InvalidMedia(
            "HEVC YUV420 output dimensions must be even".into(),
        ));
    }
    let frame_rate = first
        .inspection
        .fps
        .filter(|fps| fps.is_finite() && *fps > 0.0)
        .ok_or_else(|| {
            Error::InvalidMedia("HEVC export requires a known positive source frame rate".into())
        })?;
    let mut formats = Vec::new();
    for (index, chapter) in sequence.chapters.iter().enumerate() {
        DecodedLayout::inspect(chapter)?;
        preparation.calibration(index, cancel)?;
        resolve_color_lut(&chapter.inspection.metadata, config.color_conversion)?;
        inspect_lens_formats(chapter, cancel, &mut formats)?;
        if chapter
            .inspection
            .fps
            .is_none_or(|fps| (fps - frame_rate).abs() > 1e-9)
        {
            return Err(Error::MissingCapability(
                "source frame rate changes between recording chapters".into(),
            ));
        }
    }
    let mut warnings = sequence.warnings.clone();
    let candidates = hevc_encoder_candidates(options.acceleration);
    let bit_depth = select_depth(
        options.bit_depth,
        &formats,
        config,
        &candidates,
        &mut warnings,
    )?;
    let encoder_candidates = candidates
        .into_iter()
        .filter(|codec| bit_depth == VideoBitDepth::Eight || main10_format(*codec).is_some())
        .map(|codec| codec.name().to_owned())
        .collect::<Vec<_>>();
    if encoder_candidates.is_empty() {
        return Err(Error::MissingCapability(
            "no eligible HEVC encoder is available for the selected acceleration policy".into(),
        ));
    }
    // Validate enabled restoration before creating output or panorama buffers.
    let mut underwater =
        underwater_color::UnderwaterProcessor::new(config.underwater_color, Some(frame_rate))?;
    underwater.prepare(projection.width, projection.height)?;
    let range = VideoRange::new(options.start, options.duration, Some(sequence.duration))?;
    let duration = range
        .effective_duration(Some(sequence.duration))
        .expect("known source duration");
    if config.backend == ProcessingBackend::Gpu
        && !crate::media::MediaCapabilities::detect().gpu_available
    {
        return Err(Error::MissingCapability(
            "the requested GPU stitch backend is unavailable".into(),
        ));
    }
    let audio_tracks = if options.audio == AudioPolicy::Copy {
        audio::AudioLayout::inspect(sequence)?.track_count()
    } else {
        0
    };
    if options.audio == AudioPolicy::Copy {
        warnings.push(if audio_tracks == 0 { "The recording contains no audio; the exported video will be silent.".into() }
            else { "Original audio is copied without re-encoding; cuts use complete compressed packets at recording and chapter boundaries.".into() });
    }
    Ok(VideoPreflight {
        bit_depth,
        projection,
        duration,
        frame_rate,
        chapter_count: sequence.chapters.len(),
        audio_tracks,
        encoder_candidates,
        warnings,
    })
}

/// Inspect native lens formats and automatic HEVC encoder candidates without
/// preparing calibration, motion, models or rendered frames. This only plans
/// precision. Use video preflight to validate all remaining export options.
pub fn inspect_video_bit_depth(
    sequence: &RecordingSequence,
    config: &StitchConfig,
    requested: VideoBitDepth,
) -> Result<(VideoBitDepth, Vec<String>)> {
    inspect_video_bit_depth_with_cancel(sequence, config, requested, &AtomicBool::new(false))
}

/// As in [inspect_video_bit_depth], interrupting superseded assessments between chapters.
pub fn inspect_video_bit_depth_with_cancel(
    sequence: &RecordingSequence,
    config: &StitchConfig,
    requested: VideoBitDepth,
    cancel: &AtomicBool,
) -> Result<(VideoBitDepth, Vec<String>)> {
    render::check_cancel(cancel)?;
    if sequence.chapters.is_empty() {
        return Err(Error::InvalidMedia("recording sequence is empty".into()));
    }
    if requested == VideoBitDepth::Eight {
        return Ok((requested, Vec::new()));
    }
    let mut formats = Vec::new();
    for chapter in &sequence.chapters {
        inspect_lens_formats(chapter, cancel, &mut formats)?;
    }
    let mut warnings = Vec::new();
    let depth = select_depth(
        requested,
        &formats,
        config,
        &hevc_encoder_candidates(MediaAcceleration::Auto),
        &mut warnings,
    )?;
    Ok((depth, warnings))
}

struct LensPrecision {
    high_depth: bool,
    main10: bool,
}

impl LensPrecision {
    fn inspect(pixel: ffmpeg::format::Pixel, color: VideoColorInfo) -> Result<Self> {
        validate_transfer(color.transfer)?;
        let high_depth = pixel.descriptor().is_some_and(|descriptor| {
            // SAFETY: FFmpeg owns this immutable, static descriptor. The first
            // component holds luma (or red), independent of chroma subsampling.
            unsafe { (*descriptor.as_ptr()).comp[0].depth > 8 }
        });
        let main10 = matches!(high_depth_yuv420_layout(pixel), Some((10, ..)))
            && color.yuv_metadata(pixel).is_some();
        Ok(Self { high_depth, main10 })
    }
}

fn inspect_lens_formats(
    chapter: &crate::RecordingChapter,
    cancel: &AtomicBool,
    formats: &mut Vec<LensPrecision>,
) -> Result<()> {
    render::check_cancel(cancel)?;
    validate_sdr_metadata(&chapter.inspection.metadata)?;
    for decoder in PairedReader::validate_chapter(chapter)? {
        render::check_cancel(cancel)?;
        formats.push(LensPrecision::inspect(
            decoder.format(),
            VideoColorInfo {
                range: decoder.color_range(),
                matrix: decoder.color_space(),
                primaries: decoder.color_primaries(),
                transfer: decoder.color_transfer_characteristic(),
                chroma_location: decoder.chroma_location(),
            },
        )?);
    }
    Ok(())
}

fn select_depth(
    requested: VideoBitDepth,
    formats: &[LensPrecision],
    config: &StitchConfig,
    candidates: &[ffmpeg::Codec],
    warnings: &mut Vec<String>,
) -> Result<VideoBitDepth> {
    if requested == VideoBitDepth::Eight {
        return Ok(VideoBitDepth::Eight);
    }
    if requested == VideoBitDepth::Auto && !formats.iter().any(|lens| lens.high_depth) {
        return Ok(VideoBitDepth::Eight);
    }
    let reason = if formats.is_empty() || !formats.iter().all(|lens| lens.main10) {
        "10-bit export requires native 10-bit YUV420 with supported color metadata on every lens and chapter"
    } else if config.color_plus
        || config.deflicker
        || config.underwater_color.mode != crate::UnderwaterColorMode::Off
    {
        "10-bit export is incompatible with Color Plus, deflicker or underwater restoration"
    } else if !candidates
        .iter()
        .any(|codec| main10_format(*codec).is_some())
    {
        "10-bit export requires a compatible HEVC Main 10 encoder for the selected acceleration policy"
    } else {
        return Ok(VideoBitDepth::Ten);
    };
    if requested == VideoBitDepth::Ten {
        return Err(Error::MissingCapability(reason.into()));
    }
    warnings.push(format!("{reason}. Exporting 8-bit video instead."));
    Ok(VideoBitDepth::Eight)
}

pub(super) fn export_video(
    sequence: RecordingSequence,
    config: StitchConfig,
    output: VideoDestination,
    options: VideoExportOptions,
    context: ExportContext,
    started: Instant,
) -> Result<ExportResult> {
    let requested = config.backend;
    let VideoDestination {
        path: output,
        mut directory,
    } = output;
    run_with_backend_fallback(
        requested,
        &context,
        "video export",
        |selected, reported, fallback| {
            let mut config = config.clone();
            config.backend = selected;
            export_attempt(
                &sequence,
                &config,
                &output,
                &mut directory,
                &options,
                &context,
                started,
                reported,
                fallback,
            )
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn export_attempt(
    sequence: &RecordingSequence,
    config: &StitchConfig,
    output: &Path,
    directory: &mut ExportDirectory,
    options: &VideoExportOptions,
    context: &ExportContext,
    started: Instant,
    requested: ProcessingBackend,
    fallback: Option<GpuFailure>,
) -> Result<ExportResult> {
    context.check_cancelled()?;
    let first = sequence
        .chapters
        .first()
        .ok_or_else(|| Error::InvalidMedia("recording sequence is empty".into()))?;
    validate_video_export_config(&first.inputs, output, options)?;
    ffmpeg::init().map_err(|error| media_error("initializing FFmpeg", error))?;
    // Runtime GPU opening uses the typed failure path for whole-job Auto retry.
    let mut stitcher = StitchSession::select(config.backend, requested, fallback, context)?;
    stitcher.set_seam_mode(config.seam_mode)?;
    context.emit(ExportEvent::BackendSelected(Box::new(
        stitcher.report.clone(),
    )));
    let mut preparation = render::PreparedRecording::new(sequence.clone(), config.clone());
    let report = inspect_video(sequence, config, options, &mut preparation, &context.cancel)?;
    let mut enhancements = enhancements::Enhancements::new(config)?;
    let mut underwater = underwater_color::UnderwaterProcessor::new(
        config.underwater_color,
        Some(report.frame_rate),
    )?;
    for warning in &report.warnings {
        context.emit(ExportEvent::Warning(warning.clone()));
    }
    let mut range = VideoRange::new(options.start, options.duration, Some(sequence.duration))?;
    let start = options.start.unwrap_or_default();
    let end = start
        .checked_add(report.duration)
        .ok_or_else(|| Error::InvalidMedia("video interval overflow".into()))?;
    let total = Some((report.duration.as_secs_f64() * report.frame_rate).ceil() as u64);
    let mut reader = if options.duration.is_some() {
        PairedReader::open_range(sequence, start, end)?
    } else {
        PairedReader::open(sequence, start)?
    };
    let mut audio_layout = if options.audio == AudioPolicy::Copy {
        Some(audio::AudioLayout::inspect(sequence)?)
    } else {
        None
    };
    if audio_layout
        .as_ref()
        .is_some_and(|layout| layout.track_count() > 0)
    {
        reader.enable_audio();
    }
    let mut writer: Option<HevcWriter> = None;
    // The export loop already checks decoded pairs against both endpoints.
    if config.stabilization != Stabilization::Off
        && (options.start.is_some() || options.duration.is_some())
    {
        preparation.set_motion_selection(MotionSelection::Trim { start, end });
    }
    let mut prepared_index = None;
    let mut last_optics = None;
    let mut frames_written = 0_u64;
    let mut progress = ProgressGate::new();
    while let Some(pair) = reader.next_pair(&context.cancel)? {
        context.check_cancelled()?;
        let queued_audio = reader.take_audio_packets();
        let output_timestamp = match range
            .classify(FrameTimestamp::Pts(pair.timestamp_micros), |time| {
                reader.pair_before(&pair, time)
            })? {
            VideoRangeDecision::Before => continue,
            VideoRangeDecision::End => {
                if let Some(writer) = &mut writer {
                    for (chapter, packet) in queued_audio {
                        writer.write_audio(
                            chapter,
                            packet,
                            range
                                .first_included_timestamp
                                .expect("encoded frame origin"),
                            end,
                        )?;
                    }
                }
                break;
            }
            VideoRangeDecision::Include(timestamp) => timestamp,
        };
        let prepared =
            preparation.prepare_with(pair.chapter_index, &context.cancel, |chapter| {
                if let Some(current) = &chapter.stabilizer {
                    context.emit(ExportEvent::StabilizationPrepared(current.diagnostics()));
                    for warning in current.warnings() {
                        context.emit(ExportEvent::Warning(warning.clone()));
                    }
                }
            })?;
        if prepared_index != Some(pair.chapter_index) {
            underwater.reset();
            enhancements.reset();
            stitcher.set_color_lut(prepared.color_lut.clone());
            last_optics = prepared.calibration.optical_resolution.clone();
            prepared_index = Some(pair.chapter_index);
        }
        let media_time = Duration::from_micros(
            u64::try_from(pair.timestamp_micros)
                .map_err(|_| Error::InvalidMedia("negative recording frame time".into()))?,
        );
        if progress.ready() {
            emit_video_progress(
                context,
                ExportPhase::Stitching,
                frames_written,
                total,
                Some(media_time),
                started,
            );
        }
        let motion = stitch_motion(
            prepared.stabilizer.as_ref(),
            FrameTimestamp::Pts(pair.source_timestamp_micros),
        )?;
        let decoded = native_pair(&pair);
        let projection = video_projection(config, options, &decoded)?;
        let restoration = Some(underwater.frame(pair.timestamp_micros, false));
        let panorama = if report.bit_depth == VideoBitDepth::Ten {
            stitcher.stitch_video_ten(
                decoded,
                &prepared.calibration,
                projection,
                &motion,
                &context.cancel,
            )?
        } else if enhancements.enabled() {
            let frame = stitcher.stitch(
                decoded,
                &prepared.calibration,
                projection,
                &motion,
                &context.cancel,
                restoration,
            )?;
            StitchedVideoFrame::Rgb(enhancements.process(frame, pair.timestamp_micros)?)
        } else {
            stitcher.stitch_video(
                decoded,
                &prepared.calibration,
                projection,
                &motion,
                &context.cancel,
                restoration,
            )?
        };
        context.check_cancelled()?;
        let writer = match &mut writer {
            Some(writer) => writer,
            slot @ None => {
                if let Some(layout) = &mut audio_layout {
                    layout.select_start(&pair);
                }
                let opened = HevcWriter::new_with_audio(
                    output,
                    directory,
                    panorama.width(),
                    panorama.height(),
                    report.frame_rate,
                    options.quality,
                    HevcEncodingPolicy {
                        acceleration: options.acceleration,
                        bit_depth: if report.bit_depth == VideoBitDepth::Ten {
                            options.bit_depth
                        } else {
                            VideoBitDepth::Eight
                        },
                        direct_bt709_yuv: panorama.is_gpu_yuv420(),
                        converted_rec709: stitcher.color_lut.is_some(),
                    },
                    audio_layout.take(),
                )?;
                if report.bit_depth != opened.encoder_report.bit_depth {
                    context.emit(ExportEvent::Warning(
                        "No HEVC Main 10 encoder opened for this video. Exporting 8-bit video instead.".into(),
                    ));
                }
                context.emit(ExportEvent::EncoderSelected(opened.encoder_report.clone()));
                slot.insert(opened)
            }
        };
        writer.write_stitched(&panorama, output_timestamp, frames_written)?;
        stitcher.recycle_video_frame(panorama);
        for (chapter, packet) in queued_audio {
            writer.write_audio(
                chapter,
                packet,
                range
                    .first_included_timestamp
                    .expect("encoded frame origin"),
                end,
            )?;
        }
        frames_written = frames_written
            .checked_add(1)
            .ok_or_else(|| Error::InvalidMedia("frame counter overflow".into()))?;
    }
    let mut writer = writer.ok_or_else(|| {
        Error::InvalidMedia("requested video interval contains no decodable frames".into())
    })?;
    reader.finish_audio(end, &context.cancel)?;
    for (chapter, packet) in reader.take_audio_packets() {
        writer.write_audio(
            chapter,
            packet,
            range
                .first_included_timestamp
                .expect("encoded frame origin"),
            end,
        )?;
    }
    emit_video_progress(
        context,
        ExportPhase::Finalizing,
        frames_written,
        total,
        None,
        started,
    );
    let video_bit_depth = Some(writer.encoder_report.bit_depth);
    writer.finish(context)?;
    Ok(ExportResult {
        warnings: context.warnings(),
        video_bit_depth,
        outputs: vec![output.to_path_buf()],
        frames_written,
        elapsed: started.elapsed(),
        backend: stitcher.report,
        optics: last_optics,
    })
}

struct ProgressGate {
    last: Option<Instant>,
}
impl ProgressGate {
    fn new() -> Self {
        Self { last: None }
    }
    fn ready(&mut self) -> bool {
        let now = Instant::now();
        if self
            .last
            .is_none_or(|last| now.duration_since(last) >= Duration::from_millis(100))
        {
            self.last = Some(now);
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ten_bit_mixed_or_higher_precision_sources_report_downconversion() {
        use ffmpeg::format::Pixel;
        ffmpeg::init().unwrap();
        let candidates = hevc_encoder_candidates(MediaAcceleration::Auto);
        let config = StitchConfig::default();
        for formats in [
            [Pixel::YUV420P10LE, Pixel::YUV420P],
            [Pixel::YUV420P12BE, Pixel::YUV420P16LE],
            [Pixel::YUV422P10LE, Pixel::YUV422P10LE],
        ] {
            let color = DecodedVideoFormat::from_frame(&ffmpeg::frame::Video::empty()).color;
            let formats = formats.map(|pixel| LensPrecision::inspect(pixel, color).unwrap());
            let mut warnings = Vec::new();
            assert_eq!(
                select_depth(
                    VideoBitDepth::Auto,
                    &formats,
                    &config,
                    &candidates,
                    &mut warnings
                )
                .unwrap(),
                VideoBitDepth::Eight
            );
            assert!(warnings
                .iter()
                .any(|w| w.contains("every lens and chapter")));
            assert!(select_depth(
                VideoBitDepth::Ten,
                &formats,
                &config,
                &candidates,
                &mut warnings
            )
            .is_err());
        }
    }
}
