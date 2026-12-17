//! Exact-source diagnostic capture. All paths/settings are explicit environment inputs.
//! This produces local investigation artifacts, not reference-quality assertions.

#[cfg(feature = "media")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use insta360_rs::media::{
        resolve_chapter_calibration, NativeColorProcessor, RecordingFrameRenderer,
    };
    use insta360_rs::staging::{DirectoryPlan, WritableFile};
    use insta360_rs::stitch::diagnostics;
    use insta360_rs::{
        ColorConversion, EquirectangularProjection, InputSet, PairedReader, ProcessingBackend,
        RecordingSequence, RollingShutterCorrection, SeamBlend, SeamMode, Stabilization,
        StitchConfig, UnderwaterColorOptions,
    };
    use std::io::{Read, Seek, SeekFrom};
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    use image::ImageEncoder;

    let input = PathBuf::from(std::env::var("INSTA360_STITCH_INPUT")?);
    let output = PathBuf::from(std::env::var("INSTA360_STITCH_OUTPUT")?);
    let directory = DirectoryPlan::new(&output)?;
    let seconds: f64 = std::env::var("INSTA360_STITCH_TIME")
        .unwrap_or_else(|_| "0".into())
        .parse()?;
    if !seconds.is_finite() || seconds < 0.0 {
        return Err("invalid diagnostic timestamp".into());
    }
    let width: u32 = std::env::var("INSTA360_STITCH_WIDTH")
        .unwrap_or_else(|_| "1920".into())
        .parse()?;
    let projection = EquirectangularProjection {
        width,
        height: width / 2,
    }
    .validate()?;
    let modes = std::env::var("INSTA360_STITCH_MODES").unwrap_or_else(|_| "off".into());
    let samples: usize = std::env::var("INSTA360_STITCH_SAMPLES")
        .unwrap_or_else(|_| "1".into())
        .parse()?;
    let warmup: usize = std::env::var("INSTA360_STITCH_WARMUP")
        .unwrap_or_else(|_| "0".into())
        .parse()?;
    if !(1..=1000).contains(&samples) || warmup > 100 {
        return Err("diagnostic samples must be 1..1000 and warmup <=100".into());
    }
    let requested_backends =
        std::env::var("INSTA360_STITCH_BACKENDS").unwrap_or_else(|_| "cpu,gpu".into());
    if requested_backends
        .split(',')
        .any(|backend| !["cpu", "gpu"].contains(&backend))
    {
        return Err("diagnostic backends must be cpu and/or gpu".into());
    }
    let stabilization = match std::env::var("INSTA360_STITCH_STABILIZATION")
        .unwrap_or_else(|_| "off".into())
        .as_str()
    {
        "off" => Stabilization::Off,
        "auto" => Stabilization::default(),
        _ => return Err("diagnostic stabilization must be off or auto".into()),
    };
    let cancel = AtomicBool::new(false);
    let sequence = RecordingSequence::single(InputSet::new(vec![input.clone()])?)?;
    let mut reader = PairedReader::open(&sequence, Duration::from_secs_f64(seconds))?;
    let pair = reader
        .next_pair(&cancel)?
        .ok_or("no frame at diagnostic timestamp")?;
    let setting = |name, default: &str| std::env::var(name).unwrap_or_else(|_| default.into());
    let rolling_shutter = match setting("INSTA360_STITCH_ROLLING_SHUTTER", "off").as_str() {
        "off" => RollingShutterCorrection::Off,
        "auto" => RollingShutterCorrection::Auto,
        "required" => RollingShutterCorrection::Required,
        _ => return Err("expected off, auto or required for rolling shutter".into()),
    };
    let seam_blend = match setting("INSTA360_STITCH_SEAM_BLEND", "auto").as_str() {
        "auto" => SeamBlend::Auto,
        "single-band" => SeamBlend::SingleBand,
        "two-band" => SeamBlend::TwoBand,
        _ => return Err("expected auto, single-band or two-band for seam blend".into()),
    };
    let flag = |name| match setting(name, "0").as_str() {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => Err(format!("{name} must be 0 or 1")),
    };
    let timing_only = flag("INSTA360_STITCH_TIMING_ONLY")?;
    let gpu_timing = flag("INSTA360_STITCH_GPU_TIMING")?;
    let config = StitchConfig {
        color_conversion: ColorConversion::Preserve,
        stabilization,
        rolling_shutter,
        seam_blend,
        ..Default::default()
    };
    let metadata = &sequence.chapters[pair.chapter_index].inspection.metadata;
    let calibration =
        resolve_chapter_calibration(&sequence.chapters[pair.chapter_index], &config, &cancel)?;
    let directory = directory.prepare()?;
    let save = |name: String,
                width: u32,
                height: u32,
                rgb: &[u8]|
     -> Result<(), Box<dyn std::error::Error>> {
        let mut file = WritableFile::temporary(&directory, ".diagnostic-")?;
        image::codecs::png::PngEncoder::new(&mut file).write_image(
            rgb,
            width,
            height,
            image::ExtendedColorType::Rgb8,
        )?;
        file.finish()?.publish_noclobber(name.as_ref())?;
        Ok(())
    };
    if !timing_only {
        let mut native = NativeColorProcessor::new(
            sequence.clone(),
            ColorConversion::Preserve,
            UnderwaterColorOptions::default(),
        )?;
        let lenses = native.process(&pair, None, &cancel)?;
        let diagnostics = diagnostics::inspect(&lenses, &calibration, projection)?;
        for (index, source) in lenses.iter().enumerate() {
            save(
                format!("source-{index}.png"),
                source.width(),
                source.height(),
                source.as_rgb8(),
            )?;
            let mask = &diagnostics.source_masks[index];
            save(
                format!("mask-{index}.png"),
                mask.width(),
                mask.height(),
                mask.as_rgb8(),
            )?;
            let projected = &diagnostics.projected[index];
            save(
                format!("projected-{index}.png"),
                projected.width(),
                projected.height(),
                projected.as_rgb8(),
            )?;
        }
        for (name, frame) in [
            ("ownership", diagnostics.ownership),
            ("detail-weights", diagnostics.detail_weights),
            ("illumination-weights", diagnostics.illumination_weights),
        ] {
            save(
                format!("{name}.png"),
                frame.width(),
                frame.height(),
                frame.as_rgb8(),
            )?;
        }
    }
    let mut results = Vec::new();
    for mode in modes.split(',') {
        let seam_mode = match mode {
            "off" => SeamMode::Fixed,
            "dynamic" => SeamMode::Dynamic,
            "opticalFlow" => SeamMode::OpticalFlow,
            "ai" => SeamMode::Ai,
            _ => return Err(format!("unknown diagnostic mode {mode}").into()),
        };
        for (label, backend) in [
            ("cpu", ProcessingBackend::Cpu),
            ("gpu", ProcessingBackend::Gpu),
        ] {
            if !requested_backends.split(',').any(|value| value == label) {
                continue;
            }
            let start = Instant::now();
            let run = (|| -> insta360_rs::Result<_> {
                let constructor = RecordingFrameRenderer::new;
                #[cfg(feature = "gpu")]
                let constructor = if gpu_timing && backend == ProcessingBackend::Gpu {
                    RecordingFrameRenderer::new_with_gpu_timing
                } else {
                    constructor
                };
                #[cfg(feature = "gpu")]
                let mut gpu_samples = Vec::new();
                #[cfg(not(feature = "gpu"))]
                let gpu_samples = Vec::<serde_json::Value>::new();
                let mut renderer = constructor(
                    sequence.clone(),
                    StitchConfig {
                        seam_mode,
                        backend,
                        ..config.clone()
                    },
                )?;
                let frame = renderer.render(&pair, projection, &cancel)?;
                let cold_ms = start.elapsed().as_secs_f64() * 1000.0;
                let mut durations = Vec::with_capacity(samples);
                let mut identical = true;
                for iteration in 0..warmup + samples {
                    let started = Instant::now();
                    let repeated = renderer.render(&pair, projection, &cancel)?;
                    if iteration >= warmup {
                        durations.push(started.elapsed().as_secs_f64() * 1000.0);
                        #[cfg(feature = "gpu")]
                        if gpu_timing && backend == ProcessingBackend::Gpu {
                            gpu_samples.push(renderer.gpu_timings());
                        }
                    }
                    identical &= frame.frame == repeated.frame;
                }
                Ok((frame, cold_ms, durations, identical, gpu_samples))
            })();
            match run {
                Ok((frame, cold_ms, durations, identical, gpu_samples)) => {
                    if !timing_only {
                        save(
                            format!("{mode}-{label}.png"),
                            frame.frame.width(),
                            frame.frame.height(),
                            frame.frame.as_rgb8(),
                        )?;
                    }
                    results.push(serde_json::json!({"mode": mode, "backend": frame.backend, "info": frame.info,
                        "confidenceCoverage": frame.stitch_plan.as_ref().map(|plan| plan.confidence_coverage()),
                        "rgbSha256": insta360_rs::assets::sha256(frame.frame.as_rgb8()).to_hex(),
                        "gpuPassTimings": gpu_samples, "coldMs": cold_ms, "warmMs": durations.iter().sum::<f64>() / durations.len() as f64, "warmSamplesMs": durations, "repeatIdentical": identical}));
                }
                Err(error) => results.push(
                    serde_json::json!({"mode": mode, "backend": label, "error": error.to_string()}),
                ),
            }
        }
    }
    let mut source = std::fs::File::open(&input)?;
    let length = source.metadata()?.len();
    let edge_len = length.min(1_048_576) as usize;
    let mut edge = vec![0; edge_len * 2];
    source.read_exact(&mut edge[..edge_len])?;
    source.seek(SeekFrom::Start(length - edge_len as u64))?;
    source.read_exact(&mut edge[edge_len..])?;
    let report = serde_json::json!({
        "source": input, "bytes": length, "edgeSampleSha256": insta360_rs::assets::sha256(&edge).to_hex(),
        "edgeSampleDefinition": "first and last min(1 MiB, file length) concatenated",
        "requestedSeconds": seconds, "timestampMicros": pair.timestamp_micros,
        "sourceTimestampMicros": pair.source_timestamp_micros,
        "camera": metadata.camera_name, "firmware": metadata.firmware,
        "projection": projection, "gpuTimingRequested": gpu_timing,
        "resolvedSeamBlend": seam_blend.resolve(&calibration),
        "sourceFormats": [format!("{:?}",pair.a.format()), format!("{:?}",pair.b.format())],
        "samples": samples, "warmup": warmup, "debugAssertions": cfg!(debug_assertions),
        "diagnosticOrientation": "Source masks, per-lens projections and ownership are unstabilized; rendered mode images use config.stabilization",
        "crop": metadata.crop_window, "calibration": calibration, "config": config, "results": results,
        "qualification": "Diagnostic output; not independent Studio or physical-camera quality evidence"
    });
    let mut file = WritableFile::temporary(&directory, ".diagnostic-")?;
    serde_json::to_writer_pretty(&mut file, &report)?;
    file.finish()?.publish_noclobber("report.json".as_ref())?;
    println!("{}", output.join("report.json").display());
    Ok(())
}

#[cfg(not(feature = "media"))]
fn main() {
    eprintln!("stitch_diagnostics requires the media feature");
}
