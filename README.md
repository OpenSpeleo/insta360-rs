# insta360-rs

Portable Rust tooling for inspecting, calibrating, stitching, and exporting
Insta360 INSV media on macOS (Apple Silicon), Windows, and Linux.

`insta360-rs` is designed for geometry-stable 360° output, with underwater
photogrammetry as its primary use case. It reads the factory calibration and
capture metadata stored in each recording, stitches through a deterministic CPU
renderer or a portable `wgpu` compute renderer, and can export equirectangular
images or HEVC MP4 video through FFmpeg.

> **Project status: experimental 0.1.** Packet-preserving stream and metadata
> extraction is camera-independent and accepts one- or two-file input sets.
> Decoded export accepts registered cameras with supported V1/V2/V3/V6
> calibrations and validated dual-track, two-file, or packed panorama layouts.
> Real-recording qualification remains limited; see the support table below. The
> API may change before 1.0.

The project is independent and is not affiliated with or endorsed by Insta360.
It does not link or execute vendor runtime libraries. Licensed Insta360 and
Studio data resources are embedded in an integrity-checked bundle; possessing
those assets does not imply that their algorithms are implemented or qualified.

## What it does

- Probes large INSV files without scanning their complete video payload.
- Opens file-backed stream objects for encoded packet access and seekable frame
  decoding without intermediate files.
- Extracts every demuxed stream, packet timing/index, codec extradata, side
  data, container metadata, and proprietary ExtraInfo record without decoding,
  stitching, or transcoding. Compatible streams also receive best-effort
  standalone codec-copy remuxes.
- Parses ISO-BMFF tracks and the indexed Insta360 trailer.
- Retains camera name, firmware, serial, layout, codec, crop, rotation, timing,
  gyro/exposure record descriptors, accessory state, optical profiles, and
  current/original factory offsets.
- Parses V1, V2, V3, and V6 offset layouts with portable projection
  implementations. V1/V2 preserve native fields and share normalized polynomial
  parameters; their provenance distinguishes recorded coefficients, dedicated
  native table rows and explicit native defaults.
- Uses per-recording intrinsics, distortion, principal points, extrinsics, and
  embedded optical-profile curves instead of substituting generic calibration.
- Resolves X5 Dive Case Pro underwater metadata to the correct refractive
  profile when the required physical curves are present.
- Produces fixed-geometry 2:1 equirectangular panoramas with deterministic
  masks, seams, and low-frequency overlap color matching.
- Converts identified X5 and X6 I-Log footage to Rec.709 using each camera’s
  Studio 3D LUT on CPU or GPU, or preserves I-Log for downstream grading.
- Exports selected PNG/JPEG frames through the Rust API and PNG frames through
  the CLI.
- Exports HEVC MP4 video with 8-bit or native 10-bit YUV420 through compatible
  FFmpeg encoders.
- Runs calibrated stitching on CPU everywhere or through native `wgpu`
  Metal/D3D12/Vulkan compute backends.
- Provides progress events, cancellation, bounded pipeline queues, whole-job
  GPU-to-CPU fallback, and verified output publication.
- Offers PyO3 bindings for standard CPython 3.11+ and free-threaded CPython
  3.15+.

Packet-preserving extraction does not spatially split a packed dual-fisheye
frame. Stitched exports use software decoding; native random-access previews can
use hardware decoding with software fallback. The optional `ai-stitching`
feature enables AI seam inference. Stitched images use 8-bit color. Explicit
HDR/PQ/HLG/Dolby stitched input is rejected until tone mapping is supported.
Gravity-referenced stabilization uses compact raw gyro samples, source lens axes
and exposure clocks. Rolling-shutter correction uses the recorded sensor
duration, crop and orientation. The recording tests cover X4, X4 Air, X5 and X6.
Compatible inputs from other cameras use the same algorithms. The
[Studio processing stages](docs/studio-reference.md) are available separately
from [file stabilization](docs/stabilization.md).

## Camera support

The registry identifies ONE, ONE X, ONE R/RS panorama modules, ONE X2, X3, X4,
X4 Air, X5 and X6. Camera recognition, decoded-layout support, accessory
conversion, and real-recording qualification are separate contracts.

| Operation                                | Implemented scope                                                                                                  | Qualification limit                                                                               |
| ---------------------------------------- | ------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------- |
| Metadata and encoded extraction          | Camera-independent one/two-file inputs; all packet bytes and metadata retained                                     | Codec-copy convenience files depend on the muxer                                                  |
| Calibration inspection                   | V1/V2/V3/V6, camera-scoped optical IDs                                                                             | V1 sensor-crop conversion remains unavailable                                                     |
| CPU/GPU stitching and image/video export | Registered V1/V2/V3/V6 calibrations; validated dual-track, two-file, or metadata-proven horizontal packed panorama | X4 guard, X4 Air bare, X5 Pro underwater and X6 dual-track recording tests                        |
| Housing and guards                       | Automatic recorded-state detection and independent explicit overrides                                              | Only registered profiles and evidence-backed conversions; see the complete catalog                |
| X5 Pro correction                        | State 10/11 selects lens 119/120, native physical curves and distinct radial masks                                 | Corrected geometry supersedes earlier results using 117/118                                       |
| Stabilization/readout                    | Gravity-referenced motion and rolling-shutter correction for compatible compact raw IMU recordings                 | X6 qualification covers the recorded dual 1920×1920 mode with separate exposure clocks            |
| I-Log conversion                         | Matched I-Log to Rec.709 profiles plus explicit low-level LUT APIs                                                 | SDR only, including native 10-bit video                                                           |
| Underwater restoration                   | Opt-in AI restoration with the independent MNN engine                                                              | Formula/resource/inference tests, without Studio pixel-equivalence or scene-quality qualification |

The
[X4 LFS recording](tests/fixtures/recordings/README.md#insta360-x4-dual-lens-video)
covers dual HEVC tracks, AAC, plastic guards, a bare V3 trailer and continuous
global stabilization with independently measured shutter-readout correction.
Sparse indices address the original recording. HEVC MP4 exports carry the `hvc1`
sample entry for native macOS playback. See
[X4 calibration and motion](docs/stabilization.md) for the evidence and readout
limits. The same fixture suite covers the X4 Air clip with bare lenses and
separate exposure clocks, the X5 Pro underwater clip with a dedicated timecode
track, and X6 10-bit BT.709 footage with an indexed trailer inside a padded box.
[Recording inventory](tests/fixtures/recordings/README.md).

Input layout is validated from the actual streams and metadata, never inferred
solely from the camera name. Extraction leaves packed fisheyes packed. Decoded
exports preserve calibrated pixel ownership and use fixed seams by default;
source housing masks are radial, while recorded sensor crops normalize
calibration coordinates.

See the [generated housing and provenance catalog](docs/housing-catalog.md),
[housing selection and limitations](docs/housings.md), and
[testing boundaries](docs/testing.md). Missing housing models produce explicit
errors. Compiled GPU support still requires a usable adapter. All decoded
exports require suitable FFmpeg decoders and export encoders.

## Installation

### Rust library from crates.io

Once published, add the parser and low-level CPU primitives with:

```sh
cargo add insta360-rs
```

For packet-preserving extraction and CPU file workflows:

```sh
cargo add insta360-rs --features media
```

Add portable GPU stitching with:

```sh
cargo add insta360-rs --features media,gpu
```

The package name uses a hyphen; Rust code imports it as `insta360_rs`. The
minimum supported Rust version is 1.90, checked in CI with all library features.

### Command-line application

CPU-capable CLI:

```sh
cargo install insta360-rs --features cli --locked
```

CLI with the native `wgpu` backend for the current platform:

```sh
cargo install insta360-rs --features cli,gpu --locked
```

The `media` and `cli` features require FFmpeg headers and linkable `avcodec`,
`avformat`, `avutil`, and `swscale` libraries at build time. If FFmpeg is
dynamically linked, its shared libraries must also be discoverable at runtime.
HEVC video export requires at least one usable HEVC encoder in that FFmpeg
build, either software such as libx265 or a supported platform encoder.
Extraction requires demuxer/muxer support, but no decoder, encoder, GPU, camera
profile, or calibration.

After installation, inspect the actual host rather than assuming acceleration is
available:

```sh
insta360-rs capabilities
insta360-rs capabilities --json
```

### From source

From the standalone `insta360-rs` checkout, first make FFmpeg development and
link libraries discoverable by `ffmpeg-next`, then install the CLI:

```sh
cargo install --path . --features cli,gpu --locked
```

For an in-tree build and capability smoke test:

```sh
cargo run --features cli,gpu -- capabilities
```

Run the test suite with all optional paths enabled:

```sh
cargo test --locked --all-targets --all-features
```

## Cargo features

| Feature | Default | Purpose                                                                                                                                   | Extra runtime requirement                                        |
| ------- | :-----: | ----------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------- |
| none    |   ✅    | Bounded INSV parser, metadata, profiles, calibration, telemetry, motion, and deterministic CPU stitch primitives                          | None                                                             |
| `media` |   ❌    | Direct stream readers, packet/metadata extraction and codec-copy remux, decoded frame export, HEVC MP4 export, progress, and cancellation | Linkable FFmpeg; deploy shared libraries when dynamically linked |
| `gpu`   |   ❌    | Safe `wgpu` compute stitcher and adapter discovery                                                                                        | Compatible native GPU adapter and driver                         |
| `cli`   |   ❌    | Builds the `insta360-rs` executable; implies `media`                                                                                      | FFmpeg                                                           |

`gpu` does not imply `media`: applications can use the low-level GPU stitcher
with their own decoded frames. Enable both for GPU file conversion.

## Direct stream access and extraction

```sh
insta360-rs extract recording.insv extracted
```

Use `extract(&InputSet, output_dir)` from Rust or
`insta360_rs.extract(input, output_dir)` from Python. To read packets or seek
and decode unstitched frames directly from the original file, use `MediaSource`
and `MediaStream`; no intermediate MP4 is created. See
[stream access and extraction](docs/extraction.md) for API examples, the output
layout, preservation guarantees, and storage requirements.

## Rust quick start

### Probe without decoding video

The default feature set is sufficient:

```rust
use insta360_rs::{probe, InputSet};

fn main() -> insta360_rs::Result<()> {
    let inputs = InputSet::discover("recording.insv")?;
    let info = probe(&inputs)?;

    println!("camera: {:?}", info.camera);
    println!("video tracks: {}", info.video_tracks.len());
    println!("offset versions: {:?}", info.offset_versions);
    println!("optical profiles: {:?}", info.optical_profiles);
    Ok(())
}
```

`InputSet::discover` finds the matching `_00_` or `_10_` file for paired
recordings when it exists. The CLI `extract` command performs this discovery for
one input; `probe` requires both paths explicitly.

### Extract encoded streams and metadata

This requires `features = ["media"]` and works independently of decoded
stitching support:

```rust
use insta360_rs::{extract, InputSet};

fn main() -> insta360_rs::Result<()> {
    let inputs = InputSet::discover("recording.insv")?;
    let report = extract(&inputs, "recording-extracted")?;

    println!(
        "{} streams, {} ExtraInfo records",
        report.stream_count, report.record_count
    );
    println!("manifest: {}", report.manifest_path.display());
    for warning in report.warnings {
        eprintln!("warning: {warning}");
    }
    Ok(())
}
```

The destination must be absent or an empty, non-symlink directory. Work is
staged beside it and published only after every input succeeds. The report
contains absolute output, manifest, and artifact paths plus counts and warnings.

### Export an X5 video

This example requires `features = ["media", "gpu"]` and explicitly disables
stabilization. Use `Stabilization::DirectionLock` for gravity-referenced output
with a fixed initial heading; exposure-file PTS mapping is supported.

```rust
use std::time::Duration;

use insta360_rs::{
    AudioPolicy, ColorConversion, EquirectangularProjection, Exporter,
    InputSet, MediaAcceleration, OpticalConfig, ProcessingBackend,
    Stabilization, StitchConfig, VideoExportOptions,
};

fn main() -> insta360_rs::Result<()> {
    let inputs = InputSet::discover("recording.insv")?;
    let config = StitchConfig {
        optics: OpticalConfig::default(),
        stabilization: Stabilization::Off,
        backend: ProcessingBackend::Auto,
        color_conversion: ColorConversion::Auto,
        ..StitchConfig::default()
    };
    let exporter = Exporter::new(inputs, config)?;

    let result = exporter
        .export_video(
            "stitched.mp4",
            VideoExportOptions {
                quality: 90,
                audio: AudioPolicy::Drop,
                acceleration: MediaAcceleration::Auto,
                projection: Some(EquirectangularProjection {
                    width: 5760,
                    height: 2880,
                }),
                start: Some(Duration::from_secs(120)),
                duration: Some(Duration::from_secs(60)),
                ..VideoExportOptions::default()
            },
        )
        .wait()?;

    println!("wrote {:?} with {:?}", result.outputs, result.backend.selected);
    Ok(())
}
```

`ExportJob` also exposes bounded progress-event polling and cancellation. A
successful `wait()` is the publication contract.

## CLI usage

```text
insta360-rs extract <INPUT> [<SECOND_INPUT>] <OUTPUT_DIR> [--json]
insta360-rs probe <INPUT>... [--json]
insta360-rs export-frames <INPUT> <OUTPUT_DIR> \
  (--indices <N,...> | --timestamps <SECONDS,...>) [OPTIONS]
insta360-rs export-video <INPUT> <OUTPUT.mp4> [OPTIONS]
insta360-rs capabilities [--json]
```

Run `insta360-rs <COMMAND> --help` for the generated reference.

### Extract encoded streams and metadata

With one input, the matching paired lens file is discovered automatically:

```sh
insta360-rs extract recording.insv recording-extracted
```

Or supply a split pair explicitly and return the completed report as JSON:

```sh
insta360-rs extract \
  VID_20240101_120000_00_001.insv \
  VID_20240101_120000_10_001.insv \
  recording-extracted \
  --json
```

`extract` accepts exactly one or two inputs and no stitch, color, quality, or
GPU options. With two inputs it validates and orders `_00_` before `_10_`. The
destination must be absent or an empty, non-symlink directory. Extraction checks
every staged input before publication. Windows keeps an existing empty directory
on NTFS or ReFS and moves the manifest last. See
[publication and recovery](docs/extraction.md#publication-and-recovery) before
retrying an interrupted transfer.

Each source is written below `input-00`, `input-01`, and so on. Every stream
directory contains `packets.bin`, `packets.jsonl`, `extradata.bin`,
`side_data.bin`, and `metadata.json`; a compatible codec-copy operation also
adds `media.mp4`, `.mkv`, `.m4a`, or `.mka`. Container artifacts retain
non-`mdat` boxes, `mdat` headers, the raw ExtraInfo tail and records, decoded
known metadata JSON, and calibration/profile payloads. The root `manifest.json`
describes every artifact and preservation limit. This is component extraction,
not a byte-for-byte backup of unused `mdat` space, and raw plus playable copies
can require roughly twice the encoded media size.

Without `--json`, stdout reports input/stream/record counts and output paths;
warnings use stderr. With `--json`, stdout is an `ExtractionReport` containing
`output_dir`, `manifest_path`, `input_count`, `stream_count`, `record_count`,
`files`, and `warnings`.

### Inspect an INSV

```sh
insta360-rs probe recording.insv
insta360-rs probe recording.insv --json
```

For a two-file recording, pass the pair in primary/secondary order:

```sh
insta360-rs probe VID_20240101_120000_00_001.insv \
  VID_20240101_120000_10_001.insv --json
```

Probe reads the ISO-BMFF headers, movie metadata, trailer index, and bounded
metadata record. It does not decode every frame or scan the entire media
payload.

### Export stitched frames

By timestamps:

```sh
insta360-rs export-frames recording.insv frames \
  --timestamps 1.0,2.5,4.0 \
  --width 5760 \
  --housing auto \
  --stabilization off \
  --backend auto
```

By zero-based decoded frame indices:

```sh
insta360-rs export-frames recording.insv frames \
  --indices 0,30,60 \
  --stabilization off \
  --backend cpu
```

Exactly one of `--indices` or `--timestamps` is required. CLI frame export
writes `frame_<selection>.png`. The Rust and Python APIs additionally expose
JPEG output. `--width` must be a non-zero even panorama width; height is always
`width / 2`. Without it, the default panorama is twice the fisheye track width.

### Convert an INSV to stitched MP4

```sh
insta360-rs export-video recording.insv stitched.mp4 \
  --start 120 \
  --duration 60 \
  --width 5760 \
  --quality 90 \
  --audio drop \
  --housing auto \
  --stabilization off \
  --color-conversion auto \
  --backend auto \
  --media-acceleration auto
```

Video export accepts the same supported packed, dual-track and paired files as
[sequence stitching](docs/sequence-stitching.md). The default `--bit-depth auto`
preserves native 10-bit SDR when the selected effects and encoder support it.
Use `--bit-depth 10` to require HEVC Main 10 or `--bit-depth 8` for
compatibility. Existing output files are never overwritten.

`--start` and `--duration` are source-relative seconds. The interval is
half-open, `[start, start + duration)`, and the first output frame is rebased to
timestamp zero. Omit `--duration` to continue to the end.

During export, `<output>.insta360-rs-part` is deliberately incomplete and will
usually not open in VLC even if renamed to `.mp4`: FFmpeg has not written the
MP4 trailer. On success the encoder is flushed, the trailer is written, and the
temporary file is renamed into a vacant destination. Failure or cancellation
removes the working file only when the job can still verify ownership.

### CLI options

Shared stitch options:

| Option                                        | Values                                                                                                     | Default          | Meaning                                                                                                                                              |
| --------------------------------------------- | ---------------------------------------------------------------------------------------------------------- | ---------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- |
| `--housing`                                   | `auto`, `none`, `venture-case`, `dive-case`, `spherical-dive-case`, `invisible-dive-case`, `dive-case-pro` | `auto`           | Requested physical housing; explicit values override detection.                                                                                      |
| `--environment`                               | `auto`, `air`, `underwater`                                                                                | `auto`           | Medium surrounding the lenses/housing.                                                                                                               |
| `--lens-accessory`                            | `auto`, `none`, lens guards, protectors and ND filters                                                     | `auto`           | Independent lens accessory; see `--help` and the housing catalog.                                                                                    |
| `--mounting-accessory`                        | `auto`, `none`, `dive-buddy`                                                                               | `auto`           | Independent mount selection; incompatible combinations fail.                                                                                         |
| `--underwater-color`                          | `off`, `ai`                                                                                                | `off`            | Explicit color restoration after stitching.                                                                                                          |
| `--underwater-strength`, `--underwater-style` | Strength 0–1 and preset `A`, `B`, `C` or `D`                                                               | Mode-specific    | AI defaults to full strength and preset A.                                                                                                           |
| `--stabilization`                             | `off`, `flow-state`, `direction-lock` (Studio variants unavailable)                                        | `direction-lock` | Gravity-referenced correction with validated exposure/video timing.                                                                                  |
| `--rolling-shutter`                           | `auto`, `off`, `required`                                                                                  | `auto`           | Source-sensor motion correction; requires an enabled stabilization mode.                                                                             |
| `--backend`                                   | `auto`, `cpu`, `gpu`                                                                                       | `auto`           | Stitch renderer. `auto` attempts GPU and may restart the whole job on CPU. Explicit choices are strict.                                              |
| `--stitching-optimization`                    | `off`, `dynamic`, `optical-flow`, `ai`                                                                     | `off`            | Align the overlap. Off retains the calibrated projection.                                                                                            |
| `--seam-blend`                                | `auto`, `single-band`, `two-band`                                                                          | `auto`           | Blend lens colors across the overlap independently of alignment.                                                                                     |
| `--color-conversion`                          | `auto`, `preserve`, `i-log-to-rec709`                                                                      | `auto`           | Converts identified X5 or X6 I-Log to Rec.709 with the matching LUT, preserves encoded values, or explicitly requests conversion for unmarked I-Log. |
| `--color-plus`                                | flag                                                                                                       | off              | Predict and apply an adaptive RGB8 color table.                                                                                                      |
| `--deflicker`                                 | flag                                                                                                       | off              | Smooth exposure across continuous RGB8 frames using model-estimated motion.                                                                          |

Frame-selection options:

| Option         | Values                               | Default | Meaning                                                                                                   |
| -------------- | ------------------------------------ | ------- | --------------------------------------------------------------------------------------------------------- |
| `--indices`    | comma-separated integers             | none    | Zero-based synchronized decoded-frame indices. Conflicts with `--timestamps`.                             |
| `--timestamps` | comma-separated non-negative seconds | none    | Selects the first synchronized frame at or after each source-relative target. Conflicts with `--indices`. |

Output-size option for frames and video:

| Option    | Values                | Default        | Meaning                                |
| --------- | --------------------- | -------------- | -------------------------------------- |
| `--width` | non-zero even integer | source-derived | Equirectangular width; height is half. |

Video-only options:

| Option                 | Values                         | Default | Meaning                                                    |
| ---------------------- | ------------------------------ | ------- | ---------------------------------------------------------- |
| `--bit-depth`          | `auto`, `8`, `10`              | `auto`  | Preserve source precision or require a fixed output depth. |
| `--quality`            | `1..=100`                      | `90`    | HEVC quality target.                                       |
| `--start`              | non-negative seconds           | `0`     | Source-relative start.                                     |
| `--duration`           | positive seconds               | to end  | Requested interval length; zero is rejected.               |
| `--audio`              | `drop`, `copy`                 | `drop`  | Copy compatible original AAC/ALAC packets or omit audio.   |
| `--media-acceleration` | `auto`, `software`, `hardware` | `auto`  | HEVC encoder selection, independent of the stitch backend. |

`--media-acceleration hardware` requires an eligible hardware HEVC encoder;
`software` requires a software encoder. `auto` tries hardware encoders first
with either stitch backend and falls back to software when hardware encoders are
unavailable or fail to open. Export decoding is software in every mode, and an
encoder failure after frames have already been submitted does not restart the
job.

### Choosing the seam blend

Both `export-frames` and `export-video` accept `--seam-blend`. The default
`auto` uses two bands to smooth brightness differences, except with the
recognized X4 plastic guard pair where a single band avoids a dark arc.

To reduce work in the overlap, try a single band on a short clip and check for
visible brightness changes at the seam.

```sh
insta360-rs export-video recording.insv sample.mp4 --duration 5 --seam-blend single-band
```

This keeps the selected alignment and stabilization. For a separate speed
tradeoff, `--rolling-shutter off` keeps global stabilization but skips motion
correction during sensor readout. Check fast pans for distortion. See
[stitch settings](docs/settings.md#seam-alignment-and-blending).

### Direction Lock

Direction Lock preflight validates the gyro data and timestamp mapping:

```sh
insta360-rs export-video recording.insv locked.mp4 \
  --audio drop \
  --stabilization direction-lock
```

Both modes use the full recording's IMU pre-roll and actual presentation
samples, so selected timestamps and video trims retain the same heading anchor.
`--rolling-shutter auto` is the default; use `required` to demand sensor readout
correction or `off` to apply only global stabilization. `--stabilization off`
bypasses motion entirely and conflicts with `--rolling-shutter required`.
Missing timing, unknown sensor profiles, unreliable initial gravity, saturation,
and telemetry gaps fail preflight. Auto reports unavailable readout correction.

See [stabilization conventions and limits](docs/stabilization.md) for metadata
requirements and the distinction between horizon leveling and absolute heading.

## GPU processing

The GPU path is compute-only and uses safe `wgpu`; no vendor runtime or graphics
API type crosses the public API boundary.

```text
INSV → FFmpeg software decode
     → direct YUV420 upload (8-bit or 10-bit), or CPU swscale to RGB
     → wgpu projection + distortion + masks + radiometry + seam blending
     → optional bundled X5 or X6 I-Log 3D LUT
     → GPU RGB still, 8-bit YUV420 video or packed 10-bit RGB
     → synchronous CPU-visible readback
     → Rust PNG/JPEG encoder, or FFmpeg HEVC encoder
```

The adapter, device, pipelines, bind groups, and dimension-dependent buffers are
retained and reused for a job. Projection, bilinear sampling, optical validity
masks, overlap statistics, color gains, single-band or two-band blending,
optional 3D LUT, and video RGB-to-YUV420 conversion run on the GPU.

For stitched exports, decoding remains on the CPU, each frame is synchronously
read back, and FFmpeg receives CPU-visible output. Native random-access previews
separately support hardware decoding with software fallback. Export hardware
decode surfaces, native decoder-to-wgpu sharing, zero-copy encoder surfaces, and
asynchronous frame slots are not implemented.

`--backend auto` attempts one complete GPU export. Only a typed GPU
initialization or processing failure triggers cleanup and a complete restart on
CPU; it never mixes CPU and GPU frames in one result. `--backend gpu` and
`--backend cpu` never fall back.

### GPU platform support

This crate uses wgpu's native backend names but deliberately enables only one
backend per supported desktop OS. Upstream wgpu may support additional targets
or APIs that are not compiled here.

| Target  | wgpu backend compiled by `insta360-rs` | GPU stitching | Camera corpus exercised | CPU fallback |
| ------- | -------------------------------------- | :-----------: | :---------------------: | :----------: |
| macOS   | Metal                                  |      ✅       | ✅ One Apple/Metal host |      ✅      |
| Windows | Direct3D 12                            |      ✅       |       ❌ Pending        |      ✅      |
| Linux   | Vulkan                                 |      ✅       |       ❌ Pending        |      ✅      |

OpenGL/GLES is not enabled. A compiled backend still requires a compatible
adapter and driver; check `insta360-rs capabilities` on the target machine.

GPU stitching and hardware encoding are independent. Depending on the FFmpeg
build and host, encoder discovery may find VideoToolbox, Media Foundation,
NVENC, AMF, VAAPI, libx265, or libkvazaar. `capabilities` reports the exact
encoders visible at runtime.

## Calibration and underwater capture

Factory calibration belongs to the recording. Rust and Python use one
[`OpticalConfig`](docs/housings.md#selection-and-overrides) in
`StitchConfig.optics`. Each component defaults to automatic detection.
Resolution follows this order:

1. explicit caller housing, environment, lens accessory and mounting components;
2. conclusive recorded accessory/offset state and automatic guard result;
3. lens type already encoded in the current offset;
4. when recording media is available, a
   [calibrated image comparison](docs/housings.md#image-based-resolution) for
   inconclusive automatic guards and generic dive housings on supported
   single-file panoramas;
5. an explicit ambiguity or unsupported-conversion error.

Registry values supply camera-family FOV, blend angle, lens identity, and mask
recipes that are not per-device measurements. They never replace the recording's
intrinsics, distortion coefficients, principal points, or extrinsics. A valid
recorded blend angle takes precedence, including after housing conversion.

For the supplied X5 recording with Dive Case Pro underwater selected,
`optics.housing=Auto` reads offset state 10 and converts the type-113 V6 factory
calibration to Pro type 119. Pro has different physical curves and a different
contour from the standard Invisible Dive Case (117/118). Do not select an
underwater profile only because a scene visually contains water: the setting
describes the camera, housing, and medium that created the refractive geometry.

For photogrammetry, keep output dimensions, optical setup, stabilization, seam,
and color pipeline identical across the dataset. The default fixed seam avoids
dynamic optical-flow changes in high-frequency feature ownership.

See [calibration](docs/calibration.md) and [settings](docs/settings.md) for the
offset layouts, profile conversion, masks, and recommended capture policy.

## Bundled licensed Insta360 and Studio assets

The library ships original Insta360 and Studio data resources through six
licensed data dependencies, including the complete underwater AI resource group
and Studio video stitching model 13001 with its five-file CoreML reference
group. The files live under `data/*/assets/` in this repository; each published
crate stays below 10 MB. They are compiled into the library with
`include_bytes!` and available directly at runtime.

The bundle currently contains:

- camera configuration JSON for ONE X (One2), ONE X2, OneR/OneRS, X3, X4, X4
  Air, X5, and X6;
- X5, X6, Ace Pro 2, and Luna I-Log-to-Rec.709 LUTs;
- the Studio desktop model catalog and ISO/FOV sharpening parameters;
- seven camera-accessory SVM files and five cooling-shell SVM files;
- AI-seam, ColorPlus, deflicker, defringe, and JPEG-denoise model payloads; and
- original neural preset/deep-feature models, vector database and four style
  presets.

`BundledAssetProvider::manifest()` returns the validated manifest.
`BundledAssetProvider` then serves only manifest-declared paths and verifies
each requested payload's byte length and SHA-256 digest before returning it:

```rust
use insta360_rs::assets::{AssetPolicy, BundledAssetProvider, OpenCvLinearSvm};

fn main() -> insta360_rs::assets::AssetResult<()> {
    let bundle = BundledAssetProvider::manifest()?;
    let asset = bundle
        .load_verified(
            &BundledAssetProvider,
            "camera-accessory-svm-0db3a7a0-xml",
            AssetPolicy::Required,
        )?
        .expect("required bundled asset");
    let svm = OpenCvLinearSvm::parse_xml(&asset.bytes)?;

    println!(
        "{} resources; {} support vectors",
        bundle.assets.len(),
        svm.support_vectors.len()
    );
    Ok(())
}
```

Applications may alternatively use `DirectoryAssetProvider` or
`InMemoryAssetProvider` for an application-controlled bundle. Paths are confined
below the provider root, and compatibility checks can restrict an asset to a
camera, lens ID, and Rust target.

Qualification records testing history. The loader checks actual compatibility
and integrity independently. The crate can parse OpenCV linear-SVM payloads and
validate the full video and underwater resource groups. Explicit underwater AI
restoration and video AI stitching execute their verified resources through
independently built MNN 3.6.2 (`mnn-src = "=3.6.2"`). Inference prefers Metal on
macOS and Vulkan on Linux/Windows, with high precision and CPU
initialization/operator fallback. This choice is independent of the stitch
renderer. Standalone Linux consumers need an available `libvulkan.so` loader and
a compatible driver; see
[native prerequisites](docs/CI.md#optional-ai-native-prerequisite). Video AI
stitching includes cylindrical belt preparation, bidirectional confidence checks
and shared CPU/GPU flow compositing; see
[model qualification](docs/ai-stitching-model.md). Camera/platform release
qualification remains separate from these opt-in paths. The camera-specific SVM
feature extractor, defringe, denoise and CoreML execution remain unavailable.
The geometry-stable default does not silently invoke learned-model resources.

[ColorPlus and deflicker](docs/asset-usage.md#colorplus-and-deflicker) are
optional RGB8 media stages using the `ai-stitching` feature. They can be enabled
separately with any seam mode. Deflicker needs consecutive frames.

The project Apache-2.0 license covers project-authored code. The original
Insta360 resources retain their vendor licensing, and downstream distributors
remain responsible for ensuring that their use and redistribution are covered.
See [licensed assets](docs/licensed-assets.md), [packaging](docs/packaging.md),
the [literal copy inventory](docs/sdk-provenance.md), and
[NOTICE.md](NOTICE.md).

## Python

The PyO3 package targets Python 3.11+ and exposes `probe`, blocking
packet-preserving `extract`, `capabilities`, frame/video export, job polling and
cancellation, camera metadata, housing and color-conversion enums, backend
selection, and media-acceleration policy. The
[wheel targets](src-python/docs/installation.md#wheel-compatibility) include
standard CPython 3.11+ and free-threaded CPython 3.15+. Wheels are not yet
release-qualified or published.

When wheels become available, installation will use:

```sh
pip install insta360-rs
```

The distribution name is `insta360-rs`; import it as `insta360_rs`:

```python
from insta360_rs import extract

report = extract("recording.insv", "recording-extracted")
print(report.manifest_path, report.stream_count, report.warnings)
```

Python extraction releases the GIL and uses the same sibling discovery and
destination rules as the CLI. Stitched-video calls can retain compatible
original AAC/ALAC audio with `AudioPolicy.COPY` or omit it with `DROP`. The
asset-provider layer is not yet exposed as a Python conversion argument.

See [Python bindings](docs/python.md) for examples and wheel targets.

## Current limitations

- High-level media export requires a supported calibration and validated
  dual-track, two-file or explicitly marked packed panorama layout per chapter.
  Rust `Exporter::from_sequence` exports the available validated chapters
  through one video writer; split metadata does not establish whole-recording
  coverage. See [sequence stitching](docs/sequence-stitching.md).
- Packed ONE X-X3 video is preserved as one encoded stream; extraction does not
  synthesize separate decoded lens tracks from that packed frame.
- V1 sensor-crop conversion remains unsupported; its native polynomial
  projection does not establish real-camera qualification.
- Stabilization requires compact raw IMU data and a compatible axis mapping.
  Edited or unsupported recording clocks and unknown sensor transforms fail
  explicitly.
- Sensor-crop normalization is supported for established V2/V3/V6 coordinate
  mappings; unsupported source orientations fail explicitly. Readout correction
  has separate profile constraints; see the stabilization documentation.
- Recorded factory gyro calibration values are retained; their undocumented bias
  ordering is not guessed. Six-axis fusion cannot remove absolute yaw drift.
- Stitched-export decoding is software-only; GPU output still requires
  synchronous readback.
- Native 10-bit video export requires a compatible HEVC Main 10 encoder. RGB8
  effects require 8-bit output. Extraction preserves the coded packets.
- Stitched audio copy supports compatible AAC/ALAC tracks with complete-packet
  cuts; unsupported audio formats can be preserved by container extraction.
- Defringe and JPEG denoise remain inactive.
- Additional camera families have synthetic decoded-layout and calibration
  coverage; real-camera golden corpora remain necessary for release
  qualification.
- Windows D3D12 and Linux Vulkan paths compile but still need real-X5 release
  qualification.

## Documentation

- [INSV format](docs/INSV_FORMAT.md)
- [Architecture](docs/architecture.md)
- [Public API](docs/public-api.md)
- [Stream access and extraction](docs/extraction.md)
- [Calibration](docs/calibration.md)
- [Housing selection and provenance](docs/housings.md)
- [Generated housing catalog](docs/housing-catalog.md)
- [Settings](docs/settings.md)
- [GPU and performance](docs/performance.md)
- [Testing](docs/testing.md)
- [Python bindings](docs/python.md)
- [Packaging](docs/packaging.md)
- [Bundled asset usage](docs/asset-usage.md)
- [Licensed asset architecture](docs/licensed-assets.md)
- [Literal asset copy inventory](docs/sdk-provenance.md)

## Development

This independent Cargo workspace contains the library, six data crates, and
Python bindings. The root `[workspace.package]` table shares version, author,
repository, edition, and minimum Rust version; all members use one `Cargo.lock`.

From the repository root:

The all-features configuration builds the pinned MNN 3.6.2 engine through Cargo
and requires CMake and a C/C++ compiler; see [CI setup](docs/CI.md).

```sh
cargo fmt --all -- --check
cargo test --locked --all-targets --all-features
cargo clippy --workspace --locked --all-targets --all-features -- -D warnings
```

Media tests require the FFmpeg build environment described under
[Installation](#from-source). Some real-media tests run only when their fixture
environment variable is configured. The Python binding is built and tested from
`src-python`. Default workspace commands select the library and data crates; run
`cargo test --locked -p insta360-rs-python` to test the bindings separately.

No automated or production path invokes an Insta360 executable or library.

## License

Project-authored code is licensed solely under the
[Apache License, Version 2.0](LICENSE.md).

See [NOTICE.md](NOTICE.md) for trademark and resource-provenance information.
