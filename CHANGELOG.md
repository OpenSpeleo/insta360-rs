# Changelog

The most important insta360-rs product updates are listed here. This is a
curated, high-level release history; routine maintenance and implementation
details are intentionally omitted.

## Unreleased

### Features

- Identify exposure simulation and image processing records in X4 Air metadata
  exports. 1954735
- Group camera and accessory settings in `OpticalConfig` and choose underwater
  color presets by name (A–D). See the
  [migration guide](docs/housings.md#migrating-existing-configurations). f32a7b4
- Choose how to blend brightness differences at panorama seams. 93e863b
- Use AI stitching, stabilization and rolling shutter correction on more
  compatible 360° recordings.
- Enhance panorama colors with ColorPlus and smooth flicker in video. d98eacd
- Identify compatible lens guards and dive cases from the footage when recording
  details are inconclusive. d98eacd
- Preserve 10-bit color when exporting supported 360° recordings with a
  compatible encoder. d98eacd
- Restore underwater colors with AI on supported panoramas. 7f94fd8
- Convert X6 I-Log recordings to standard viewing color. 7f94fd8

- Stitch and stabilize supported Insta360 X4 footage with the recorded lens
  guards, resume preview at intact frames after video damage, and export
  playable clips from intact sections. 526b227

- Export gravity and motion observations for photogrammetry, retaining usable
  observations around telemetry gaps, gravity support across continuous
  chapters, and accumulated motion through direction reversals. Provide
  refinable camera initialization when strict calibration transfer is
  unavailable.

- Consolidate recording metadata alongside continuous camera streams.

- Use available graphics hardware for AI underwater color restoration and
  stitching. f97b7fa

### Performance

- Sample synchronized fisheye pairs faster on supported hardware. 6e796e1
- Render stitched panoramas faster with rolling shutter correction enabled.
  93e863b
- Playback clients can limit how many lens pairs they decode between previews.
  b4c36db

### Fixes

- Fix vertical steps at panorama seams caused by incorrect lens rotations.
  8188c82
- Improve stabilization for compatible Insta360 X4 recordings.
- Preserve existing destination folders when extraction fails on Windows and
  protect unrelated files when an export is interrupted or redirected. 4fe2a21
- Report overly long export paths before publishing a recording with
  inaccessible files. 4fe2a21
- Prevent unfamiliar camera names from selecting another model's stabilization.
- Keep stabilization aligned with each lens on compatible split and packed
  recordings.
- Allow trimmed video exports to finish when damaged frames beyond the cut can
  be skipped.
- Keep extracted audio in sync through recording boundaries, omit empty tracks
  and flag soundtrack changes between parts.
- Flag conflicting lens assignments and invalid sensor crops, and prevent
  automatic accessory detection from overriding damaged lens information.
- Find the final preview frame across gaps or earlier missing frames and number
  saved images correctly.
- Preserve colors in 8-bit stitched videos when applying effects.
- Keep renamed 360° lens pairs together when both originals are selected.
  d98eacd
- Improve lens guard stitching and keep stabilization aligned with the selected
  frames on trimmed clips.
- Keep rapid preview seeks accurate and flag empty video trims before export on
  supported recordings.
- Keep time-lapse chapters together and detect HDR on either lens. 7f94fd8

- Open, stabilize and stitch supported Insta360 X6 footage with rolling-shutter
  correction in the verified dual-lens mode. 526b227

- Improve compatibility of exported HEVC videos with macOS players.

### Platform support

- Python wheels now support free-threaded CPython 3.15 and require CPython 3.11
  or later.
- macOS releases now require Apple Silicon.

## v0.2.1 - 2026-10-28

### Performance

- Automatically use available hardware encoders for faster video exports.
  3dbdfb7

### Fixes

- Fix loading of affected Insta360 X4 recordings. f299983
- Prevent black or incorrect stitched panoramas on Windows. d66773c

## v0.2.0 - 2026-09-13

### Features

- Choose Dynamic, Optical Flow or AI stitching optimizations, or keep them off.
  c8f88dc
- Select housing corrections automatically from recorded settings, with
  independent housing, environment, lens-accessory and mounting controls.
  7f8324f
- Stitch registered camera families from supported dual-track, two-file and
  packed panoramas, including V1 calibration. 7f8324f
- Apply Legacy or AI underwater color restoration to native fisheye images and
  stitched panoramas. e2e1411
- Export compatible split recordings as continuous 360° videos with original
  audio, or extract synchronized fisheye frames and complete source archives.
  84430e5

### Performance

- Faster underwater color restoration and repeated panorama previews. c8f88dc
- Faster synchronized fisheye previews when moving through a recording. c8f88dc

### Fixes

- Improve X5 underwater housing correction and prevent unstable seam distortion.
  c8f88dc
- Correct X5 Dive Case Pro selection, radial housing masks and recorded
  sensor-window calibration. 7f8324f
- Correct polynomial projection and housing conversion for unequal lens
  calibrations. 7f8324f
- Improve recording discovery, exact frame selection, and stabilization across
  split-video boundaries. a5aec20
- Preserve original audio timing in stitched video exports, including trimmed
  clips. bc10f30

## v0.1.0 - 2026-09-09

### Features

- Work with Insta360 recordings through Rust, Python 3.10+, and command-line
  workflows on macOS, Windows, and Linux. c43d98a
- Inspect ONE X, ONE X2, X3, X4, X5, and X6 recording metadata, including camera
  details, video tracks, capture settings, accessories, and factory calibration.
  c43d98a
- Open single-file and paired recordings, with automatic companion-file
  discovery for extraction and supported APIs. c43d98a
- Extract original encoded video, audio, and other streams with their timing and
  metadata, preserving packet payloads without transcoding. Compatible streams
  can also be saved as standalone playable files. c43d98a
- Export container metadata, proprietary recording records, and understood
  calibration data for further analysis while retaining unknown records. c43d98a
- Read encoded packets and seek decoded source frames directly from recordings
  without creating intermediate media files. c43d98a
- Access recorded gyro, acceleration, and exposure samples for motion analysis
  and synchronization. c43d98a
- Inspect V1, V2, V3, and V6 factory calibration and use V2, V3, and V6
  projection geometry through the Rust stitching API. c43d98a
- Stitch X5 single-file, dual-track recordings into 2:1 equirectangular
  panoramas using per-recording calibration, fixed seams, and overlap color
  matching for consistent photogrammetry output. c43d98a
- Resolve recorded optical setups and apply X5 Dive Case Pro air and underwater
  calibration when the required profile data is available. c43d98a
- Stabilize supported X5 recordings with Direction Lock or horizon leveling that
  preserves camera heading. Apply rolling-shutter correction when the required
  sensor profile and motion data are available. c43d98a
- Convert X5 I-Log footage to Rec.709 or preserve stitched I-Log values for
  downstream grading. c43d98a
- Export selected X5 panorama frames as PNG or JPEG through the APIs, or PNG
  through the CLI, with frame-index, timestamp, and API sampling-range selection
  and configurable output resolution. c43d98a
- Export complete X5 recordings or selected time intervals as 8-bit HEVC MP4
  video, with configurable resolution and quality. c43d98a
- Monitor export progress, poll and cancel background jobs, and publish
  completed outputs without overwriting existing files. c43d98a
- Inspect available GPU and HEVC encoding capabilities and select processing and
  encoding backends independently. c43d98a
- Access bundled camera profiles and color LUTs, or supply application-managed
  resources through the Rust API. c43d98a

### Performance

- Inspect large INSV recordings without scanning the complete video payload.
  c43d98a
- Accelerate calibrated stitching on native Metal, Direct3D 12, and Vulkan GPUs,
  with automatic CPU fallback. Real-recording GPU validation currently covers
  macOS Metal. c43d98a
- Use available hardware HEVC encoders or software encoding through FFmpeg.
  c43d98a
