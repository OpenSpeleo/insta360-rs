# Conversion settings

## User-facing controls

Keep the normal path small:

- Set **optics** with an `OpticalConfig` in `StitchConfig.optics`. Its
  `housing`, `environment`, `lens_accessory` and `mounting_accessory` default to
  `Auto`. Explicit components override metadata. Housing values distinguish
  standard Invisible Dive Case from Dive Case Pro. Ambiguous or conflicting
  selections fail explicitly. See [housings](housings.md).
- **Stabilization**: `DirectionLock` holds the initial heading with a level
  horizon; `FlowState` preserves heading while leveling; `Off` bypasses motion.
  Both enabled modes use six-axis fusion, with no absolute compass reference.
- **Rolling shutter**: `Auto` (default), `Off`, or `Required`. Auto corrects
  supported sensor readout and reports any omission. Off retains global
  stabilization only. Required fails when the metadata/coverage is insufficient
  and conflicts with stabilization Off. CLI: `--rolling-shutter`; Rust/Python:
  `StitchConfig.rolling_shutter`. See [stabilization](stabilization.md).
- **Stitch backend**: `Auto`, `Cpu`, or `Gpu`. `Auto` tries portable `wgpu`
  first and, only for a typed GPU initialization/processing failure, removes
  attempt-owned partial outputs and reruns the complete job on CPU. It never
  mixes renderers in one successful output. Explicit `Cpu` and `Gpu` are strict.
- **Media acceleration**: video-only `Auto`, `Software`, or `Hardware`,
  independent of the stitch backend. It currently selects the HEVC encoder;
  export decoding is software FFmpeg. `Hardware` and `Software` are strict.
  `Auto` tries hardware encoders first with either renderer, then falls back to
  software when hardware encoders are unavailable or cannot be
  configured/opened. This keeps available encoder acceleration independent of
  panorama rendering; encoder selection runs once when opening the writer, not
  per frame. Failure after encoding begins does not yet restart the complete
  export.
- **Color conversion** defaults to `Auto`, which applies the matching camera
  Rec.709 LUT when recording metadata identifies I-Log. `Preserve` keeps the
  recorded encoding. `ILogToRec709` handles older unmarked I-Log files from
  those cameras. A conversion request for X4 fails because it has no matching
  LUT. Both CPU and GPU exports apply the transform. See
  [asset usage](asset-usage.md).
- **Underwater color** defaults to `Off`. The optional `Ai` mode accepts
  strength from 0 to 1 and an `UnderwaterColorStyle` preset. The defaults are
  strength 1 and preset A. For example, use
  `--underwater-color ai --underwater-style C`. The CLI accepts letters A–D in
  either case and rejects numeric indices. Off rejects both parameters.
- **Output size**: an even, 2:1 equirectangular width/height.
- **ColorPlus and deflicker** are independent RGB8 media options. Both default
  to off. Enabling them requires the `ai-stitching` feature and the matching
  verified model. For photogrammetry, keep adaptive processing off. See
  [processing order and limitations](asset-usage.md#colorplus-and-deflicker).
- **Video interval**: optional source-relative start and duration. The start
  defaults to zero; duration defaults to the rest of the recording.
- **Still format**: PNG, or JPEG with quality 1–100.
- **Video quality/audio**: quality 1–100. `libx265` maps this to CRF; bitrate-
  driven encoders use a nonlinear quality curve that preserves the high end for
  photogrammetry and scales sublinearly with resolution (quality 85 targets
  about 36 Mb/s at 1920×960 and 140 Mb/s at 5760×2880, 29.97 fps). `Drop` omits
  audio; `Copy` preserves compatible AAC/ALAC packets and A/V timing without
  re-encoding. Cuts keep complete packets; a silent source stays silent. See
  [sequence stitching](sequence-stitching.md) for boundary rules.

## Seam alignment and blending

`StitchConfig::seam_mode` offers `Fixed` (default), `Dynamic`, `OpticalFlow`,
and `Ai`. Fixed uses calibrated optical validity and a fixed high-frequency
seam. Adaptive modes adjust local overlap alignment independently of housing,
processor selection and underwater color. `SeamMode::unavailable_reason()`
reports build requirements before model or device initialization; renderer
preparation validates actual inputs and runtime prerequisites. Unsupported
explicit choices fail without substituting a different algorithm. Algorithm
names do not establish Studio pixel parity or photogrammetry suitability. Keep
Fixed for geometry-sensitive reconstruction.

CLI: `--stitching-optimization off|dynamic|optical-flow|ai`. Python:
`StitchConfig(seam_mode=SeamMode.FIXED)` or `DYNAMIC`, `OPTICAL_FLOW`, `AI`;
`SeamMode.AI.unavailable_reason()` reports its build support.

`StitchConfig::seam_blend` controls how the CPU and GPU combine lens colors
after alignment. Both algorithms keep the same source masks, exposure gains and
detail weights.

| CLI `--seam-blend` | Rust `SeamBlend` | Python `SeamBlend` | Effect                                                                                                                      |
| ------------------ | ---------------- | ------------------ | --------------------------------------------------------------------------------------------------------------------------- |
| `auto` (default)   | `Auto`           | `AUTO`             | Use a single band for the recognized X4 plastic guard pair (lens type 107) to avoid a dark arc, and two bands otherwise.    |
| `single-band`      | `SingleBand`     | `SINGLE_BAND`      | Blend corrected colors directly. Skipping the low-pass filter reduces sampling, but a brightness step may show at the seam. |
| `two-band`         | `TwoBand`        | `TWO_BAND`         | Blend fine detail across the narrow seam and low-frequency illumination over the full valid overlap.                        |

Try `--seam-blend single-band` on scenes with similar lighting in both lenses.
Check smooth surfaces and skies for visible transitions. To evaluate sensor
readout correction separately, compare the same interval with
`--rolling-shutter auto` and `--rolling-shutter off`. The latter retains global
stabilization and can leave skew during fast motion.

## Underwater photogrammetry preset

Recommended defaults are:

```text
optical setup   explicit physical case + medium
stabilization   direction lock
seam alignment  fixed
seam blend      auto
backend         auto
media codec     auto
video quality   85 or higher
projection      5760 × 2880 when source detail supports it
still output    PNG for highest radiometric consistency, JPEG 95 when storage matters
audio           drop for still-oriented processing; copy to retain original audio
AI/restoration  disabled
```

The recommended `backend auto` attempts GPU and transparently reruns the whole
job on CPU for a typed GPU failure. Use explicit `cpu` for a reproducible CPU
reference and explicit `gpu` when failure must be surfaced rather than retried.
Retain CPU comparison output until the target adapter/backend has passed real-X5
qualification. `media codec auto` is a separate encoder policy.

Equivalent controls are:

```text
Rust    StitchConfig.backend = ProcessingBackend::{Auto,Cpu,Gpu}
        VideoExportOptions.acceleration = MediaAcceleration::{Auto,Software,Hardware}
        VideoExportOptions.bit_depth = VideoBitDepth::{Auto,Eight,Ten}
CLI     --backend auto|cpu|gpu
        --media-acceleration auto|software|hardware
        --bit-depth auto|8|10
Python  StitchConfig(backend=ProcessingBackend.AUTO|CPU|GPU)
        export_video(..., acceleration=MediaAcceleration.AUTO|SOFTWARE|HARDWARE)
        export_video(..., bit_depth=VideoBitDepth.AUTO|EIGHT|TEN)
```

The GPU export path supports safe YUV420P/RGB upload and CPU-visible readback.
Export decoding remains software. Native random-access previews separately
expose `PreviewAcceleration::Auto` and `Software`; `Auto` selects supported
hardware decoding with software fallback. The
[video output depth](sequence-stitching.md#video-precision) setting supports
`auto`, `8` and `10` under `--bit-depth`. Ten-bit export accepts planar
YUV420P10 and P010. GPU output still uses synchronous readback.

For the supplied dive-case recording, the recommended setting is
`--housing auto`. The recording explicitly carries X5 Dive Case Pro underwater
state 10, so the resolver converts its type-113 V6 factory offset to the
type-119 Pro underwater profile. Use an explicit optical setup only to override
missing or incorrect camera metadata.

Do not select an underwater profile simply because the footage visually looks
underwater. The profile models refraction introduced by a specific housing and
medium. A wrong choice changes ray geometry and can degrade camera alignment
even when the panorama looks plausible.

For dataset capture, keep output size, optical setup, seam mode, color pipeline,
and stabilization mode identical for every frame. Record the selected values in
the photogrammetry job manifest.
