//! Command-line frontend for the high-level media API.

use std::path::PathBuf;
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};

use crate::{
    probe, AudioPolicy, BackendReport, ColorConversion, EffectiveBackend,
    EquirectangularProjection, ExportResult, FrameSelection, ImageExportOptions, InputSet,
    MediaAcceleration, OpticalConfig, ProcessingBackend, RollingShutterCorrection, SeamBlend,
    SeamMode, Stabilization, StitchConfig, UnderwaterColorMode, UnderwaterColorOptions,
    UnderwaterColorStyle, VideoBitDepth, VideoExportOptions,
};

use super::{ExportEvent, ExportJob, Exporter, MediaCapabilities, VideoDestination};

#[derive(Debug, Parser)]
#[command(name = "insta360-rs", version, about)]
struct Arguments {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Copy every encoded stream, audio track, and metadata record into a folder.
    Extract {
        /// One input discovers its sibling lens; two inputs specify a split pair.
        #[arg(required = true, num_args = 1..=2)]
        input: Vec<PathBuf>,
        /// An absent or empty destination directory.
        output_dir: PathBuf,
        /// Print the completed extraction report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Inspect an INSV input without decoding the complete recording.
    Probe {
        #[arg(required = true)]
        input: Vec<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Export selected stitched images directly from INSV.
    ExportFrames {
        #[arg(required = true, num_args = 1..=2)]
        input: Vec<PathBuf>,
        output_dir: PathBuf,
        #[arg(long, value_delimiter = ',', conflicts_with = "timestamps")]
        indices: Vec<u64>,
        #[arg(long, value_delimiter = ',', conflicts_with = "indices")]
        timestamps: Vec<f64>,
        /// Equirectangular output width. Height is always width / 2.
        #[arg(long)]
        width: Option<u32>,
        #[command(flatten)]
        stitch: StitchArguments,
    },
    /// Export a stitched equirectangular HEVC MP4.
    ExportVideo {
        #[arg(required = true, num_args = 1..=2)]
        input: Vec<PathBuf>,
        output: PathBuf,
        /// Equirectangular output width. Height is always width / 2.
        #[arg(long)]
        width: Option<u32>,
        /// HEVC quality from 1 (lowest) to 100 (highest).
        #[arg(long, default_value_t = 90)]
        quality: u8,
        /// Preserve source depth when possible or require a specific depth.
        #[arg(long, value_enum, default_value_t = VideoBitDepth::Auto)]
        bit_depth: VideoBitDepth,
        /// Source-relative interval start in seconds. Defaults to zero.
        #[arg(long)]
        start: Option<f64>,
        /// Interval length in seconds. Defaults to the rest of the recording.
        #[arg(long)]
        duration: Option<f64>,
        /// Copy complete source audio packets in the selected interval, or drop audio.
        #[arg(long, value_enum, default_value_t = CliAudioPolicy::Drop)]
        audio: CliAudioPolicy,
        /// Hardware codec policy, independent of the stitch backend.
        #[arg(long, value_enum, default_value_t = CliMediaAcceleration::Auto)]
        media_acceleration: CliMediaAcceleration,
        #[command(flatten)]
        stitch: StitchArguments,
    },
    /// Print the media and acceleration capabilities of this build.
    Capabilities {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Clone, Debug, clap::Args)]
struct StitchArguments {
    #[command(flatten)]
    optics: OpticalConfig,
    #[arg(long, value_enum, default_value_t = UnderwaterColorMode::Off)]
    underwater_color: UnderwaterColorMode,
    #[arg(long)]
    underwater_strength: Option<f32>,
    /// Underwater AI preset. Defaults to A when AI restoration is enabled.
    #[arg(long, value_enum, ignore_case = true)]
    underwater_style: Option<UnderwaterColorStyle>,
    #[arg(long, value_enum, default_value_t = Stabilization::DirectionLock)]
    stabilization: Stabilization,
    /// Correct motion during sensor readout (requires stabilization).
    #[arg(long, value_enum, default_value_t = CliRollingShutter::Auto)]
    rolling_shutter: CliRollingShutter,
    #[arg(long, value_enum, default_value_t = CliBackend::Auto)]
    backend: CliBackend,
    /// Optimize seam alignment; off retains the calibrated fixed geometry.
    #[arg(long, value_enum, default_value_t = CliStitchingOptimization::Off)]
    stitching_optimization: CliStitchingOptimization,
    /// Blend aligned lens colors. Single-band skips low-frequency smoothing for speed.
    #[arg(long, value_enum, default_value_t = SeamBlend::Auto)]
    seam_blend: SeamBlend,
    /// Convert identified I-Log to Rec.709 automatically, preserve it, or request conversion explicitly.
    #[arg(long, value_enum, default_value_t = CliColorConversion::Auto)]
    color_conversion: CliColorConversion,
    /// Enhance panorama colors using the bundled ColorPlus model.
    #[arg(long)]
    color_plus: bool,
    /// Reduce flicker across consecutive video frames. Independent stills have no history.
    #[arg(long)]
    deflicker: bool,
}

#[derive(Clone, Copy, Debug, Default, ValueEnum)]
enum CliRollingShutter {
    #[default]
    Auto,
    Off,
    Required,
}

#[derive(Clone, Copy, Debug, Default, ValueEnum)]
enum CliBackend {
    #[default]
    Auto,
    Cpu,
    Gpu,
}

#[derive(Clone, Copy, Debug, Default, ValueEnum)]
enum CliStitchingOptimization {
    #[default]
    Off,
    Dynamic,
    OpticalFlow,
    Ai,
}

#[derive(Clone, Copy, Debug, Default, ValueEnum)]
enum CliColorConversion {
    #[default]
    Auto,
    Preserve,
    #[value(name = "i-log-to-rec709")]
    ILogToRec709,
}

#[derive(Clone, Copy, Debug, Default, ValueEnum)]
enum CliAudioPolicy {
    Copy,
    #[default]
    Drop,
}

#[derive(Clone, Copy, Debug, Default, ValueEnum)]
enum CliMediaAcceleration {
    #[default]
    Auto,
    Software,
    Hardware,
}

impl StitchArguments {
    fn config(&self) -> StitchConfig {
        StitchConfig {
            optics: self.optics,
            underwater_color: UnderwaterColorOptions {
                mode: self.underwater_color,
                strength: self.underwater_strength,
                style: self.underwater_style,
            },
            stabilization: self.stabilization,
            rolling_shutter: match self.rolling_shutter {
                CliRollingShutter::Auto => RollingShutterCorrection::Auto,
                CliRollingShutter::Off => RollingShutterCorrection::Off,
                CliRollingShutter::Required => RollingShutterCorrection::Required,
            },
            backend: match self.backend {
                CliBackend::Auto => ProcessingBackend::Auto,
                CliBackend::Cpu => ProcessingBackend::Cpu,
                CliBackend::Gpu => ProcessingBackend::Gpu,
            },
            seam_mode: match self.stitching_optimization {
                CliStitchingOptimization::Off => SeamMode::Fixed,
                CliStitchingOptimization::Dynamic => SeamMode::Dynamic,
                CliStitchingOptimization::OpticalFlow => SeamMode::OpticalFlow,
                CliStitchingOptimization::Ai => SeamMode::Ai,
            },
            seam_blend: self.seam_blend,
            color_plus: self.color_plus,
            deflicker: self.deflicker,
            color_conversion: match self.color_conversion {
                CliColorConversion::Auto => ColorConversion::Auto,
                CliColorConversion::Preserve => ColorConversion::Preserve,
                CliColorConversion::ILogToRec709 => ColorConversion::ILogToRec709,
            },
            ..StitchConfig::default()
        }
    }
}

pub fn run() -> crate::Result<()> {
    match Arguments::parse().command {
        Command::Extract {
            input,
            output_dir,
            json,
        } => {
            let destination = crate::extraction::ExtractionDestination::new(&output_dir)?;
            let inputs = match input.as_slice() {
                [path] => InputSet::discover(path)?,
                _ => InputSet::new(input)?,
            };
            let report = destination.extract(&inputs)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report)
                        .map_err(|error| crate::Error::Media(error.to_string()))?
                );
            } else {
                println!(
                    "extracted {} streams and {} records from {} inputs",
                    report.stream_count, report.record_count, report.input_count
                );
                println!("output: {}", report.output_dir.display());
                println!("manifest: {}", report.manifest_path.display());
                for warning in &report.warnings {
                    eprintln!("warning: {warning}");
                }
            }
        }
        Command::Probe { input, json } => {
            let info = probe(&InputSet::new(input)?)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&info)
                        .map_err(|error| crate::Error::Media(error.to_string()))?
                );
            } else {
                println!(
                    "camera: {}",
                    info.camera_name.as_deref().unwrap_or("unknown")
                );
                println!("inputs: {}", info.inputs.len());
                println!("video tracks: {}", info.video_tracks.len());
                println!("offset versions: {:?}", info.offset_versions);
                println!("optical profiles: {:?}", info.optical_profiles);
            }
        }
        Command::ExportFrames {
            input,
            output_dir,
            indices,
            timestamps,
            width,
            stitch,
        } => {
            let selection = if !indices.is_empty() {
                FrameSelection::Indices(indices)
            } else if !timestamps.is_empty() {
                FrameSelection::Timestamps(
                    timestamps
                        .into_iter()
                        .map(seconds_to_duration)
                        .collect::<crate::Result<_>>()?,
                )
            } else {
                return Err(crate::Error::InvalidMedia(
                    "provide --indices or --timestamps".into(),
                ));
            };
            let destination = crate::staging::DirectoryPlan::new(&output_dir)
                .map_err(|e| crate::error::io_error(output_dir, e))?;
            let exporter = Exporter::new(InputSet::new(input)?, stitch.config())?;
            let job = exporter.export_frames_to(
                destination,
                selection,
                ImageExportOptions {
                    scale_width: width,
                    ..ImageExportOptions::default()
                },
            );
            let result = wait_for_export(job)?;
            println!("wrote {} frames", result.frames_written);
            print_backend_report(&result.backend);
            print_performance(&result);
        }
        Command::ExportVideo {
            input,
            output,
            width,
            quality,
            bit_depth,
            start,
            duration,
            audio,
            media_acceleration,
            stitch,
        } => {
            let destination = VideoDestination::new(&output)?;
            let exporter = Exporter::new(InputSet::new(input)?, stitch.config())?;
            let options = VideoExportOptions {
                quality,
                bit_depth,
                audio: match audio {
                    CliAudioPolicy::Copy => AudioPolicy::Copy,
                    CliAudioPolicy::Drop => AudioPolicy::Drop,
                },
                acceleration: match media_acceleration {
                    CliMediaAcceleration::Auto => MediaAcceleration::Auto,
                    CliMediaAcceleration::Software => MediaAcceleration::Software,
                    CliMediaAcceleration::Hardware => MediaAcceleration::Hardware,
                },
                projection: width.map(|width| EquirectangularProjection {
                    width,
                    height: width / 2,
                }),
                start: start.map(seconds_to_duration).transpose()?,
                duration: duration.map(seconds_to_duration).transpose()?,
            };
            let result = wait_for_export(exporter.export_video_to(destination, options))?;
            if let Some(depth) = result.video_bit_depth {
                let bits = match depth {
                    VideoBitDepth::Ten => 10,
                    VideoBitDepth::Eight => 8,
                    _ => unreachable!("completed video has a concrete bit depth"),
                };
                println!("Video bit depth: {bits}");
            }
            println!("wrote {}", result.outputs[0].display());
            print_backend_report(&result.backend);
            print_performance(&result);
        }
        Command::Capabilities { json } => {
            let capabilities = MediaCapabilities::detect();
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&capabilities)
                        .map_err(|error| crate::Error::Media(error.to_string()))?
                );
            } else {
                println!("image export: {}", capabilities.image_export);
                println!("video export: {}", capabilities.video_export);
                println!("GPU compiled: {}", capabilities.gpu_compiled);
                println!("GPU available: {}", capabilities.gpu_available);
                if let Some(reason) = &capabilities.gpu_unavailable_reason {
                    println!("GPU unavailable reason: {reason}");
                }
                for adapter in &capabilities.gpu_adapters {
                    println!(
                        "GPU adapter: {} ({}, {}, {:04x}:{:04x})",
                        adapter.name,
                        adapter.backend,
                        adapter.device_type,
                        adapter.vendor,
                        adapter.device
                    );
                }
                println!("HEVC encoders: {:?}", capabilities.hevc_encoders);
            }
        }
    }
    Ok(())
}

fn wait_for_export(job: ExportJob) -> crate::Result<ExportResult> {
    let report = |event| match event {
        ExportEvent::StabilizationPrepared(description) => eprintln!("{description}"),
        ExportEvent::Warning(warning) => eprintln!("warning: {warning}"),
        _ => {}
    };
    while !job.is_finished() {
        if let Some(event) = job.recv_event_timeout(Duration::from_millis(100)) {
            report(event);
        }
    }
    while let Some(event) = job.try_event() {
        report(event);
    }
    job.wait()
}

fn print_backend_report(report: &BackendReport) {
    let selected = match report.selected {
        EffectiveBackend::Cpu => "cpu",
        EffectiveBackend::Gpu => "gpu",
    };
    println!("stitch backend: {selected}");
    if let Some(adapter) = &report.adapter {
        println!("GPU adapter: {} ({})", adapter.name, adapter.backend);
    }
    if let Some(fallback) = &report.fallback {
        println!("GPU fallback: {fallback}");
    }
}

fn print_performance(result: &ExportResult) {
    let elapsed = result.elapsed.as_secs_f64();
    println!("elapsed: {elapsed:.3}s");
    if elapsed > 0.0 {
        println!(
            "throughput: {:.2} frames/s",
            result.frames_written as f64 / elapsed
        );
    }
}

fn seconds_to_duration(seconds: f64) -> crate::Result<Duration> {
    Duration::try_from_secs_f64(seconds).map_err(|_| {
        crate::Error::InvalidMedia(
            "timestamps must be finite non-negative seconds within the supported range".into(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Environment, Housing, LensAccessory, MountingAccessory};

    #[test]
    fn parses_extract_single_and_split_inputs_without_stitch_options() {
        for paths in [vec!["primary.insv"], vec!["primary.insv", "companion.insv"]] {
            let mut args = vec!["insta360-rs", "extract"];
            args.extend(paths.iter().copied());
            args.extend(["destination", "--json"]);
            let arguments = Arguments::try_parse_from(args).expect("valid extraction command");
            let Command::Extract {
                input,
                output_dir,
                json,
            } = arguments.command
            else {
                panic!("expected extract command");
            };
            assert_eq!(input, paths.iter().map(PathBuf::from).collect::<Vec<_>>());
            assert_eq!(output_dir, PathBuf::from("destination"));
            assert!(json);
        }
        assert!(Arguments::try_parse_from(["insta360-rs", "extract", "input.insv"]).is_err());
        assert!(Arguments::try_parse_from([
            "insta360-rs",
            "extract",
            "input.insv",
            "output",
            "--quality",
            "80"
        ])
        .is_err());
    }

    #[test]
    fn rejects_unrepresentable_timestamps() {
        assert!(seconds_to_duration(-1.0).is_err());
        assert!(seconds_to_duration(f64::NAN).is_err());
        assert!(seconds_to_duration(f64::INFINITY).is_err());
        assert!(seconds_to_duration(f64::MAX).is_err());
        assert!(seconds_to_duration(u64::MAX as f64).is_err());
    }

    #[test]
    fn parses_seconds_without_losing_milliseconds() {
        assert_eq!(
            seconds_to_duration(2.5).expect("valid timestamp"),
            Duration::from_millis(2_500)
        );
    }

    #[test]
    fn parses_video_export_controls() {
        let arguments = Arguments::try_parse_from([
            "insta360-rs",
            "export-video",
            "source.insv",
            "stitched.mp4",
            "--width",
            "3840",
            "--quality",
            "85",
            "--bit-depth",
            "10",
            "--start",
            "12.5",
            "--duration",
            "60",
            "--audio",
            "drop",
            "--media-acceleration",
            "hardware",
            "--stabilization",
            "off",
            "--rolling-shutter",
            "off",
            "--backend",
            "cpu",
        ])
        .expect("valid video export arguments");

        let Command::ExportVideo {
            input,
            output,
            width,
            quality,
            bit_depth,
            start,
            duration,
            audio,
            media_acceleration,
            stitch,
        } = arguments.command
        else {
            panic!("expected export-video command");
        };
        assert_eq!(input, [PathBuf::from("source.insv")]);
        assert_eq!(output, PathBuf::from("stitched.mp4"));
        assert_eq!(width, Some(3_840));
        assert_eq!(quality, 85);
        assert_eq!(bit_depth, VideoBitDepth::Ten);
        assert_eq!(start, Some(12.5));
        assert_eq!(duration, Some(60.0));
        assert!(matches!(audio, CliAudioPolicy::Drop));
        assert!(matches!(media_acceleration, CliMediaAcceleration::Hardware));
        assert!(matches!(stitch.stabilization, Stabilization::Off));
        assert_eq!(
            stitch.config().rolling_shutter,
            RollingShutterCorrection::Off
        );
        assert!(matches!(stitch.backend, CliBackend::Cpu));
        assert_eq!(stitch.config().optics, OpticalConfig::default());
        assert_eq!(stitch.config().color_conversion, ColorConversion::Auto);
    }

    #[test]
    fn studio_modes_have_distinct_cli_values_and_cannot_fall_back() {
        for command in ["export-frames", "export-video"] {
            for (name, expected) in [
                ("studio-flow-state", Stabilization::StudioFlowState),
                ("studio-direction-lock", Stabilization::StudioDirectionLock),
            ] {
                let arguments = Arguments::try_parse_from([
                    "insta360-rs",
                    command,
                    "source.insv",
                    "output",
                    "--stabilization",
                    name,
                ])
                .expect("typed stabilization selection");
                let config = match arguments.command {
                    Command::ExportFrames { stitch, .. } | Command::ExportVideo { stitch, .. } => {
                        stitch.config()
                    }
                    _ => panic!("expected export command"),
                };
                assert_eq!(config.stabilization, expected);
                assert!(matches!(
                    config.stabilization.validate_capabilities(),
                    Err(crate::Error::MissingCapability(_))
                ));
            }
        }
    }

    #[test]
    fn both_export_commands_map_stitching_optimization_and_keep_fixed_default() {
        for command in ["export-frames", "export-video"] {
            for (value, expected) in [
                (None, SeamMode::Fixed),
                (Some("off"), SeamMode::Fixed),
                (Some("dynamic"), SeamMode::Dynamic),
                (Some("optical-flow"), SeamMode::OpticalFlow),
                (Some("ai"), SeamMode::Ai),
            ] {
                let mut args = vec!["insta360-rs", command, "source.insv", "output"];
                if let Some(value) = value {
                    args.extend(["--stitching-optimization", value]);
                }
                let arguments = Arguments::try_parse_from(args).expect("valid optimization");
                let stitch = match arguments.command {
                    Command::ExportFrames { stitch, .. } | Command::ExportVideo { stitch, .. } => {
                        stitch
                    }
                    _ => panic!("expected export command"),
                };
                let config = stitch.config();
                assert_eq!(config.seam_mode, expected);
                assert_eq!(config.seam_blend, SeamBlend::Auto);
            }
            assert!(Arguments::try_parse_from([
                "insta360-rs",
                command,
                "source.insv",
                "output",
                "--stitching-optimization",
                "unknown",
            ])
            .is_err());
        }
    }

    #[test]
    fn both_export_commands_select_blending_independently_of_alignment_and_motion() {
        for command in ["export-frames", "export-video"] {
            let parse = |blend| {
                Arguments::try_parse_from([
                    "insta360-rs",
                    command,
                    "source.insv",
                    "output",
                    "--stitching-optimization",
                    "dynamic",
                    "--rolling-shutter",
                    "off",
                    "--seam-blend",
                    blend,
                ])
            };
            for (value, expected) in [
                ("auto", SeamBlend::Auto),
                ("single-band", SeamBlend::SingleBand),
                ("two-band", SeamBlend::TwoBand),
            ] {
                let config = match parse(value).unwrap().command {
                    Command::ExportFrames { stitch, .. } | Command::ExportVideo { stitch, .. } => {
                        stitch.config()
                    }
                    _ => panic!("expected export command"),
                };
                assert_eq!(config.seam_blend, expected);
                assert_eq!(config.seam_mode, SeamMode::Dynamic);
                assert_eq!(config.rolling_shutter, RollingShutterCorrection::Off);
                assert_eq!(config.stabilization, Stabilization::DirectionLock);
            }
            assert!(parse("unknown").is_err());
        }
    }

    #[test]
    fn panorama_enhancements_are_opt_in() {
        for command in ["export-frames", "export-video"] {
            for enabled in [false, true] {
                let mut args = vec!["insta360-rs", command, "source.insv", "output"];
                if enabled {
                    args.extend(["--color-plus", "--deflicker"]);
                }
                let config = match Arguments::try_parse_from(args).unwrap().command {
                    Command::ExportFrames { stitch, .. } | Command::ExportVideo { stitch, .. } => {
                        stitch.config()
                    }
                    _ => panic!("expected export command"),
                };
                assert_eq!((config.color_plus, config.deflicker), (enabled, enabled));
            }
        }
    }

    #[test]
    fn both_export_commands_map_color_conversion_choices() {
        for command in ["export-frames", "export-video"] {
            for (value, expected) in [
                ("auto", ColorConversion::Auto),
                ("preserve", ColorConversion::Preserve),
                ("i-log-to-rec709", ColorConversion::ILogToRec709),
            ] {
                let arguments = Arguments::try_parse_from([
                    "insta360-rs",
                    command,
                    "source.insv",
                    "output",
                    "--color-conversion",
                    value,
                ])
                .expect("valid color conversion");
                let stitch = match arguments.command {
                    Command::ExportFrames { stitch, .. } | Command::ExportVideo { stitch, .. } => {
                        stitch
                    }
                    _ => panic!("expected export command"),
                };
                assert_eq!(stitch.config().color_conversion, expected);
            }
        }
    }

    #[test]
    fn named_underwater_presets_accept_either_case() {
        use UnderwaterColorStyle::{A, B, C, D};
        for (name, expected) in [("A", A), ("b", B), ("C", C), ("d", D)] {
            let arguments = Arguments::try_parse_from([
                "insta360-rs",
                "export-frames",
                "source.insv",
                "output",
                "--underwater-color",
                "ai",
                "--underwater-style",
                name,
            ])
            .unwrap();
            let Command::ExportFrames { stitch, .. } = arguments.command else {
                panic!("expected export-frames");
            };
            assert_eq!(stitch.config().underwater_color.style, Some(expected));
        }
    }

    #[test]
    fn optical_and_restoration_controls_reach_both_export_configs() {
        for command in ["export-frames", "export-video"] {
            let arguments = Arguments::try_parse_from([
                "insta360-rs",
                command,
                "source.insv",
                "output",
                "--housing",
                "dive-case-pro",
                "--environment",
                "underwater",
                "--lens-accessory",
                "none",
                "--mounting-accessory",
                "dive-buddy",
                "--underwater-color",
                "ai",
                "--underwater-strength",
                "0.4",
                "--underwater-style",
                "C",
            ])
            .unwrap();
            let stitch = match arguments.command {
                Command::ExportFrames { stitch, .. } | Command::ExportVideo { stitch, .. } => {
                    stitch
                }
                _ => unreachable!(),
            };
            let config = stitch.config();
            assert_eq!(config.optics.housing, Housing::DiveCasePro);
            assert_eq!(config.optics.environment, Environment::Underwater);
            assert_eq!(config.optics.lens_accessory, LensAccessory::None);
            assert_eq!(
                config.optics.mounting_accessory,
                MountingAccessory::DiveBuddy
            );
            assert_eq!(config.underwater_color.mode, UnderwaterColorMode::Ai);
            assert_eq!(config.underwater_color.strength, Some(0.4));
            assert_eq!(config.underwater_color.style, Some(UnderwaterColorStyle::C));
            config.underwater_color.validate().unwrap();
        }
        for (flag, value) in [
            ("--optical-setup", "strict-auto"),
            ("--housing", "unknown"),
            ("--environment", "sea"),
            ("--underwater-color", "colorplus"),
            ("--underwater-style", "2"),
            ("--underwater-style", "E"),
        ] {
            assert!(Arguments::try_parse_from([
                "insta360-rs",
                "export-video",
                "source.insv",
                "output.mp4",
                flag,
                value
            ])
            .is_err());
        }
    }

    #[test]
    fn rejects_unknown_color_conversion() {
        assert!(Arguments::try_parse_from([
            "insta360-rs",
            "export-video",
            "source.insv",
            "output.mp4",
            "--color-conversion",
            "colorplus",
        ])
        .is_err());
    }
}
