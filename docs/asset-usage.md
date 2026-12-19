# Runtime use of bundled assets

The six [data crates](packaging.md) supply 48 stored payloads through the
bundled provider. Image and video exports use the camera's own Studio I-Log
table on CPU or GPU. Table selection recognizes X5, X6, Ace Pro 2 and Luna
independently of panoramic camera registration. The recording must still supply
a compatible layout for the requested output.
[Source provenance](sdk-provenance.md) describes how the Studio and Linux SDK
resources were compared.

## Implemented color conversion

`StitchConfig::color_conversion` controls the transform.

- `Auto` (default) converts when metadata identifies I-Log. Ordinary unmarked
  recordings retain their encoding.
- `Preserve` leaves the recorded color encoding for downstream grading.
- `ILogToRec709` requests conversion for older unmarked I-Log recordings.
  Explicit standard or Dolby metadata conflicts with this request.

X5 and X6 use different 65³ tables. Both automatic and explicit conversion
require a matching camera profile. A request to convert X4 I-Log returns
`MissingCapability` because the bundle lacks an X4 LUT. HDR inputs requiring
tone mapping remain unsupported in the stitched SDR path even with `Preserve`.

Automatic conversion uses the recorded capture declaration in ExtraMetadata tag
212 (`shooting_param_info`), nested field 8. Value 2 identifies I-Log. Missing,
unknown and standard declarations leave the image unchanged. Malformed or
conflicting capture declarations reject conversion. The gamma string in tag 22
remains available for inspection and does not select a LUT.

The selected table is integrity-checked and parsed once per export attempt.
`CubeLut` implements bounded 3D CUBE parsing, per-channel domains, red-fastest
sample ordering, and trilinear interpolation. The CPU applies it in parallel to
stitched pixels. The GPU uploads samples once per frame-resource set and applies
the same table inside the stitch shader, before RGB readback or the existing
RGB-to-YUV420 pass. No GPU frame detour through a CPU color filter is required.
GPU fallback recreates the same selected transform in the CPU session.

Decoded YUV range/matrix are honored when producing RGB inputs. Converted video
uses limited-range BT.709 YUV and declares BT.709 primaries/transfer/matrix in
the HEVC stream. Unconverted video is not assigned a Rec.709 transfer curve or
gamut merely because the GPU uses a BT.709 RGB-to-YUV matrix. Conversion changes
color only; it does not alter calibration, projection, lens masks,
stabilization, or seam ownership. For
[10-bit SDR video](sequence-stitching.md#video-precision), the LUT is evaluated
before quantization on CPU and GPU.

```sh
insta360-rs export-frames input.insv frames --indices 0 --color-conversion auto
insta360-rs export-video input.insv output.mp4 --audio drop \
  --color-conversion preserve
```

```python
from insta360_rs import ColorConversion, StitchConfig

config = StitchConfig(color_conversion=ColorConversion.AUTO)
# For an older I-Log file without a recognized marker:
config.color_conversion = ColorConversion.I_LOG_TO_REC709
```

Low-level callers can load any of the four CUBEs explicitly with
`color::CubeLut::load_bundled`, call `apply_rgb8`/`sample`, or install it with
`GpuStitcher::set_color_lut`. Camera/profile selection is the low-level caller's
responsibility. Generic asset manifests and providers remain available for
inspection and model development; their model qualification flags do not
advertise additional inference capabilities.

## Assessment of bundled payloads

| Payloads                                | Count | Runtime decision                                                                                                                                                                        |
| --------------------------------------- | ----: | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| X5 and X6 I-Log CUBEs                   |     2 | Camera-specific tables for CPU and GPU image and video exports.                                                                                                                         |
| Ace Pro 2 and Luna I-Log CUBEs          |     2 | Selected on matching color metadata and camera name, independently of panoramic layout support.                                                                                         |
| CameraSDK camera configurations         |    10 | Capture modes and setting dependencies, not optical calibration. Do not restrict panorama output dimensions or replace recorded offsets with these values.                              |
| Accessory/cooling-shell SVMs            |    12 | Numeric parsing and linear evaluation work. Automatic detection still needs matching camera-specific remapping, BGR-to-gray/HOG features, thresholds, and multi-patch voting.           |
| Studio desktop model catalog            |     1 | The `studio-model-catalog` JSON identifies model IDs, file names and platforms. The stitching adapter verifies the camera-independent video model explicitly.                           |
| ColorPlus and deflicker                 |     2 | Opt-in adaptive color and temporal exposure correction for RGB8 media rendering through MNN.                                                                                            |
| Defringe and JPEG denoise               |     3 | These models require separate inference and compositing. JPEG denoising uses sensor and ISO dependent overlapping tiles.                                                                |
| Studio model 13001 and its CoreML group |     6 | The [video stitching pipeline](ai-stitching-model.md) uses the wrapped MNN model. The five CoreML files remain reference data.                                                          |
| Underwater restoration resources        |     9 | Complete nine-member AI group; explicit restoration through scalar CPU and optional independent MNN.                                                                                    |
| Studio sharpening JSON                  |     1 | X5 perspective-output tuning at heights 1080/2160 and FOVs 20/40/60/75 degrees. Strength becomes zero at 75 degrees; applying it to 360-degree output would add no intended sharpening. |

The SVM reader accepts the bundled schema's direct support-vector/alpha order.
It rejects indexed classifier decision functions, whose vector indirection is
defined separately by
[OpenCV's reader](https://github.com/opencv/opencv/blob/4.x/modules/ml/src/svm.cpp).
Prediction checks public mutable model dimensions and rejects nonfinite inputs
or results. Tests cover wrong vector order, truncated model arrays, and numeric
overflow alongside every bundled model's parsing and digest verification.

## ColorPlus and deflicker

For SDR rendering with the `ai-stitching` feature, `StitchConfig::color_plus`
and `StitchConfig::deflicker` independently opt into model processing. Both
default to false, including when reading older saved settings. They use the same
MNN runtime as AI stitching and work independently of seam mode. Missing support
or invalid assets fail before processing. The CPU and GPU media paths use the
same RGB8 postprocessing after projection, camera color conversion and
underwater restoration. Enabling these options requires RGB readback for GPU
video export and precludes 10-bit export. Disable them to preserve ungraded
values or photogrammetric consistency.

`media::StillColorPlus` reuses the verified model for independent restored
panoramas. Each call derives a fresh curve from that image. Comparing several
underwater styles can therefore share one projection pass without leaking color
history between styles.

```sh
insta360-rs export-video input.insv output.mp4 --color-plus --deflicker
```

Each renderer owns two optional sessions. Deflicker runs first so it compares
frames before the adaptive color transform. History resets on a chapter
boundary, an explicit reset, a repeated or backward timestamp, or a gap of at
least 200 ms. A first or isolated frame receives the predicted color table
immediately and no temporal exposure correction. No frame delay or
full-resolution reference panorama is needed.

- Studio model **54** predicts a 33³ RGB table. The worker at `0x11384b4`
  converts BGR to planar RGB in [0, 1]. Our input is already RGB. The model
  receives `image_in` of shape 1×3×256×256 and produces `lut_out` of shape
  1×3×1089×33. The blue-fastest output is transposed into `CubeLut` order. The
  SDK analyzes each frame, keeps 90% of the preceding table on continuous frames
  and samples trilinearly. The reference points are the Studio base
  configuration at `0x11379e4`, handle defaults at `0x329800`, timestamp
  handling at `0x327c00` and table updates at `0x32828c`.
- Studio model **207** estimates forward motion. The worker configures the model
  at `0x7171e4`, connects the panorama callback at `0x31e81c8` and estimates
  motion at `0x11ed5dc`. The SDK passes two unnormalized grayscale 1×1×544×960
  inputs, `input_0` and `input_1`, and receives `flow_f` of shape 1×2×136×240.
  It uses flow to align exposure comparisons across the panorama, wrapping
  horizontally. A median brightness ratio must have majority support among valid
  midtone samples. The causal filter smooths log exposure over 100 ms, limits
  gain to 0.8–1.25 and rejects large jumps. It applies a single gain without
  warping the panorama.

The input and decoded model identities are both checked before MNN loads each
model. The decoded SHA-256 values are
`f6aae37207a6db2476298e106e775ade461688711893429e1f9743ee9c45b2b1` (54) and
`71fc391a59f7a418f5bd51734f8aa3f26917e6d673015ea017b0b191d2d24f5c` (207).
Addresses refer to the arm64 Studio worker. Studio also has local contrast and
panorama-specific processing, and its deflicker filter has separate multi-frame
processing and end-of-clip stages at `0x7187a0` and `0x719770`. The causal
exposure filter is an SDK design. Exact Studio pixel parity remains unverified.
Tests exercise the actual models on asymmetric colors, exposure changes and
translated texture, check reset behavior and compare decoded three-frame exports
with both options enabled and disabled. The recording corpus test renders
adjacent pairs on X4, X4 Air, X5 and X6 at 512×256 with both options enabled. It
checks that output changes from the baseline and an independent still reproduces
the first frame after a reset. This covers the stitched projection only. Native
individual-lens delivery stays separate.

## Verification

Tests cover malformed CUBEs and domains, asymmetric independent interpolation
examples, original-table reference values, recording-marker parsing and
conflicts, CLI/Python option mappings, and actual image/video session output. At
RGB8 `[96, 112, 128]`, the X5 table returns `[29, 75, 112]` and the X6 table
returns `[44, 107, 143]`. Tests also check the same asymmetric fractional grid
position on each table against independently weighted original samples. GPU
tests compare transformed output with CPU application of the same table to the
unconverted panorama, allowing at most one 8-bit code value per channel. A
BT.709 primary-color test verifies the CPU encoder matrix and range.

Generated X5 dual-track INSV exports were also compared against FFmpeg's
independent `lut3d` filter with trilinear interpolation. For all three generated
frames on CPU and Metal, automatic output differs from FFmpeg's reference by at
most one 8-bit code value per channel. These tests validate the transform and
integration; they do not establish learned-model support or cross-platform
release qualification. CPU and Metal HEVC exports also decode all three frames
with the expected Auto and Preserve color tags. Video tests used VideoToolbox
because the local bundled FFmpeg runtime does not provide a software HEVC
encoder.

## Underwater restoration

Underwater restoration defaults to Off. Enabling it runs the AI models with
strength and style as the only controls. `UnderwaterColorSession` verifies
models 197 and 198, the feature database and all four style presets once. CPU
and GPU rendering share the same model pipeline. Jobs reset temporal state at
recording boundaries, on retries and before independent stills. See
[housings](housings.md) for model provenance, GPU processing and limits.

The exact-frame media API also applies these color stages to original native
lens images without optical reprojection. Full-tensor reference tests exercise
the adapter against a separate C++ Interpreter executable; temporal RGB
snapshots cover all four styles but are self-derived regression expectations.
See [reference provenance](../tests/reference/README.md) for regeneration and
qualification limits.
