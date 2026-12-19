# Public API

## Feature layers

The default crate is deliberately independent of FFmpeg and application
frameworks. It exposes:

- `container`: bounded INSV/ISO-BMFF inspection, input grouping, indexed record
  access, stitch-dispatch metadata, factory offsets, profiles, and telemetry
  descriptors. Unknown protobuf fields are retained within explicit limits.
- `profile`: ONE, ONE R/RS, ONE X through X6 and X4 Air camera aliases and
  evidence-backed lens/setup, FOV, blend-angle, projection-generation, and
  mask-recipe records.
- `calibration`: current/original offset selection, native projection parsing,
  setup validation, and camera-neutral resolved render geometry.
- `color`: verified CUBE loading, trilinear RGB sampling, and parallel RGB8
  application.
- `assets`: bundled and application-supplied model manifests/providers, policy,
  camera/lens/target compatibility, SHA-256 verification, and the trained
  linear-SVM mathematical boundary.
- `motion`: raw/common gyro decoding and `Stabilizer`, plus calibrated Z-up
  `AttitudeTrack`, `FusionOptions`, X5 IMU normalization, `FrameMotion`, and
  per-lens `ReadoutPoseTable`. The standalone decoder rejects mode 2 because its
  signature has no exposure/PTS input; file exports use the complete map.
- `telemetry` provides media-relative and signed camera-clock exposure samples.
  `decode_camera_exposure_record` requires strictly increasing timestamps. For
  [Studio exposure alignment](stabilization.md#aligning-exposure-indexed-recordings),
  create an `ExposureClockDecoder` per physical record. Call `decode_chunk` with
  complete 16-byte rows and use `discarded()` to inspect the cumulative count of
  skipped timestamps. Invalid chunks leave decoder state unchanged.
- `timing`: `ExposureTimeline` associates exposure records with actual video
  presentation order. `InsvReader::video_presentation_timestamps()` expands
  bounded `stts`/`ctts` tables with supported edit origins without reading
  `mdat`.
- `stitch`: owned RGB8 lens/panorama frames and deterministic CPU stitching.

`MediaInfo.camera_name` preserves the recorded label. Use
`MediaInfo.camera.display_name()` for the short name shown by Python's
`info.camera`. For example, the label `Insta360 B2` resolves to
`CameraModel::X4Air`, serialized as `X4Air` and displayed as `X4 Air`. Unknown
models retain their original label.

The `media` feature adds FFmpeg decoding, selected PNG/JPEG export, HEVC video
export, progress, cancellation, and exclusive publication. The `cli` feature
adds the conversion executable. Licensed Insta360 and Studio resources are
embedded in the default build through `BundledAssetProvider`. The `gpu` feature
adds adapter discovery and an explicit portable `GpuStitcher` implemented with
safe `wgpu` compute on the platform backend.

`gpu::GpuNv12Frame` borrows 8-bit Y and interleaved U/V planes with explicit
strides, matrix, range and chroma location.
`GpuStitcher::stitch_nv12_with_motion` and `stitch_nv12_to_yuv420_with_motion`
upload those planes directly, preserving the same calibration, masks, LUT and
motion policy as planar YUV420. The media renderer selects this path for FFmpeg
NV12 frames and leaves the borrowed original unchanged. For
[10-bit video](sequence-stitching.md#video-precision) P010 and planar YUV420P10
use a dedicated native path. Image and 8-bit exports still use the compatible
conversion fallback for P010.

`StitchConfig::backend` controls image reconstruction:

- `ProcessingBackend::Cpu` uses the deterministic reference renderer.
- `ProcessingBackend::Gpu` strictly requests the opt-in GPU renderer.
- `ProcessingBackend::Auto` attempts GPU, then reruns the complete operation on
  CPU only when initialization or processing returns a typed GPU failure. Before
  retry, rollback removes unchanged outputs of the failed attempt under their
  original directories. Changed entries stay in place and can prevent a retry.
  Non-GPU errors end the job.

With `media,gpu`, `RecordingFrameRenderer::new_with_gpu_timing` accepts an
explicit GPU request. Its `gpu_timings()` returns an optional
`gpu::GpuPassTimings` after a successful stitch. The ordinary constructor leaves
profiling off. See
[measurement details](performance.md#measuring-stitch-performance) for supported
intervals and hardware limitations.

The rendering backend is independent of MNN inference backend selection. A CPU
renderer can consume AI corrections computed through Metal or Vulkan; inspect
the model/session inference-backend methods for that separate capability.

`StitchConfig::seam_mode` selects `SeamMode::{Fixed,Dynamic,OpticalFlow,Ai}`.
`Fixed` is the default; it retains calibrated projection, housing exclusion and
the fixed seam. The other modes request adaptive alignment within the overlap,
independently of `ProcessingBackend`, optical accessories, motion and underwater
color. `SeamMode::unavailable_reason()` provides a cheap build reason without
loading a model or initializing a device. Source and runtime validation still
occurs during preparation; an explicit unavailable algorithm does not silently
fall back to Fixed. These names do not promise identical Insta360 Studio
results.

CLI exports use `--stitching-optimization off|dynamic|optical-flow|ai` (default
`off`). Python exposes `SeamMode.FIXED`, `DYNAMIC`, `OPTICAL_FLOW`, and `AI`
through `StitchConfig(seam_mode=...)`; each member provides
`unavailable_reason()`. Construction preserves an unavailable typed choice for
inspection; export validates its execution prerequisites.

`StitchConfig::seam_blend` selects `SeamBlend::{Auto,SingleBand,TwoBand}` on CPU
and GPU. `SingleBand` blends corrected colors directly using the detail weights.
`TwoBand` additionally smooths illumination across the overlap.
`SeamBlend::Auto.resolve(&calibration)` returns the choice for a
`ResolvedCalibration`. It selects a single band for the recognized plastic guard
pair (lens type 107) and two bands otherwise. Explicit choices override this
policy without changing alignment, stabilization or masking. Low-level callers
can use `CpuStitcher::set_seam_blend` or `GpuStitcher::set_seam_blend`.

Omitting `seam_blend` in a valid serialized configuration selects `Auto`. For
older configurations,
[move flat optical fields into `optics`](housings.md#migrating-existing-configurations)
first. For exhaustive Rust struct literals, add `seam_blend: SeamBlend::Auto` or
use `..StitchConfig::default()`. CLI and Python callers can select the same
[blend options](settings.md#seam-alignment-and-blending) with `--seam-blend` and
`StitchConfig(seam_blend=...)`.

`StitchConfig::stabilization` accepts `Off`, `FlowState` (level with the
recorded heading), and `DirectionLock` (the default, with a fixed heading).
`StudioFlowState` and `StudioDirectionLock` preserve distinct requests in
serialized configuration. Both lack a complete smoothing and projection
pipeline. Call `Stabilization::unavailable_reason()` before offering a mode,
then check recording support. An unavailable mode returns
`Error::MissingCapability` before an exporter, preview renderer or relative
stabilizer can be constructed. CLI exports use `--stabilization` with `off`,
`flow-state`, `direction-lock`, `studio-flow-state` or `studio-direction-lock`.

The Rust `motion::studio` module exposes independently verified numerical
stages. `StudioGyro::from_metadata` selects the current source convention and
`align` returns downward gravity and the rotated angular rate.
`StudioBatch::resolve` and `StudioReadout::for_exposure` implement the batch
decision and readout clock. `StudioPoseTrack::new` borrows a smoothed cache.
`StudioPoseTrack::from_box_gyro` builds one using the resolved gyro type and the
verified full-rate filter 10 configuration. `lookup` returns both the rotation
and query status. `project_v6` and `StudioV6Readout` project supplied rays and
rotations. `StudioGyroPrefilter::new(use_default_fir)` processes one
`StudioGyroSample` at a time, retaining at most two unfiltered and thirteen
filtered input rows. `integrate_box_gyro` takes a fresh, complete batch of
unaligned samples with seconds and radians per second, a resolved `StudioGyro`
and an explicit bias selection. It runs jitter rejection internally with FIR
disabled and returns one `StudioOrientation` per retained sample, including the
cumulative gravity vector. `correct_box_gravity` selects the appropriate short
or long correction from the original sample interval and retained length.
`correct_short_gravity` applies the short-batch correction to those quaternions
in place. It rejects the exceptional antiparallel path. `filter_box_gravity`
takes cumulative rotated vectors and the mean sample interval in seconds, using
one bounded output buffer. The bidirectional pass requires the full interval. It
rejects the separate short-recording branch. See
[Studio references](studio-reference.md) for intermediate units and verification
limits.

`StitchConfig::rolling_shutter` selects
`RollingShutterCorrection::{Auto,Off,Required}` (default `Auto`). Stabilization
`Off` bypasses motion; combining it with required readout correction is an
error. `ExportEvent::StabilizationPrepared` describes the selected profile and
timing; `Warning` reports omitted automatic readout correction. Low-level
CPU/GPU `stitch_with_motion` takes caller-provided camera-body poses
independently of file profiles. See [stabilization](stabilization.md) for
equations and limits.

`VideoExportOptions::acceleration` is independent. Its `Auto`, `Software`, and
`Hardware` policies currently control HEVC encoder selection, not stitching.
Explicit `Hardware` fails if no named hardware encoder can be opened. Video
export uses software decoding. Native random-access previews have a separate
hardware-decoding policy. Native GPU codec surfaces are not exposed. `Auto`
tries hardware HEVC encoders first at each eligible precision, then software. A
failure after encoding starts ends the export.

`VideoExportOptions::bit_depth` defaults to `VideoBitDepth::Auto`. For
[10-bit SDR sources](sequence-stitching.md#video-precision), automatic selection
tries every compatible Main 10 encoder before reducing precision. Use `Ten` to
require Main 10 or `Eight` for compatibility. `media::inspect_video_bit_depth`
checks source formats and the default encoder policy.
`VideoPreflight::bit_depth` includes the requested acceleration policy.
`ExportResult::video_bit_depth` reports the actual depth or `None` for images.

`VideoExportOptions::start` and `VideoExportOptions::duration` select a
source-relative half-open interval `[start, start + duration)`. Either may be
omitted: start defaults to zero and an omitted duration runs to end of source.
The decoder seeks to an earlier keyframe when necessary, discards pre-roll, and
rebases the first encoded frame to timestamp zero.

For interactive fisheye preview, `paired::PairedPreviewReader::frame_at` returns
the first exact native A/B pair at or after a recording time. It accepts
`PreviewAcceleration::Auto` or `Software`, runs each lens on its own bounded
worker, and reuses decoder resources. `next_pair` continues with exact source
samples without seeking, drains B-frames and crosses chapters. `seek_pair`
returns `None` after the last sample, distinguishing EOF from decode errors.
After an interrupted read, the next explicit seek repositions the decoder even
when the request is for time zero and no picture has yet been returned. This
keeps cancelled preroll from shifting a later request. Packed sources retain one
decoder. Export may use the single-demux `paired::PairedReader`; interactive
continuous playback can keep the same `PairedPreviewReader` used for seeking.
See [recording sequences](recording-sequences.md).

For a preview that holds the last image, use
`PairedPreviewReader::seek_pair_or_last`. It follows the same native timestamp
rule as `seek_pair` until a clean end of stream. It then searches backward one
chapter at a time, using the primary sample count to estimate an initial seek
distance. The search widens on clean EOF and drains actual pairs to the end.
This avoids decoding a fixed interval or reopening an earlier original when the
closing chapter supplies a pair. Only the selected pair needs a host transfer.
Cancellation and decoding errors propagate. A following `next_pair` returns the
successor or end of stream.

For manual still numbering, `FramePairIdentity::recording_ordinal` reads
presentation order from the active primary file's sample tables. Inspection
retains one primary sample count per chapter so earlier chapters stay closed.
For a fractional leading edit the reader can compare native intervals from the
demuxer's stream start. The result is zero-based. An unsupported mapping returns
`None`. This bounded table lookup is intended for a selected still, outside the
playback and batch rendering loops.

With the media feature, sequence inspection records a fingerprint of each opened
file's operating system identity, length and available modification time.
`chapter.inputs.open_file(index)` checks that identity on the handle it returns.
A newly constructed input set has no inspection history. Reinspect the source
when replacing a file. The check also applies to reopening preview, export,
motion and archive inputs. Stream readers check the file they inspected before
opening new packet cursors. The SDK retains no idle chapter handles and performs
no per-frame identity checks. This cannot detect every in-place edit or file
identifier reuse. Originals must remain unchanged.

`PairedReader::open_range(&sequence, start, end)` selects pairs on the recording
timeline from the inclusive start to the exclusive end. Supply a positive
interval with the start at or before the recording duration. The reader caps the
end at the duration and keeps the original chapter indices. `next_pair` returns
`None` for an empty selection and continues returning `None` after the last
selected pair. Use `open` to read through physical EOF.

For sampled images, `PairedReader::open_accelerated_range` accepts the same
interval. `next_pair_at_or_after(target, cancel)` takes an absolute recording
time, preserves exact lens timing and only materializes selected pictures. See
[recording sequences](recording-sequences.md) for recovery behavior and transfer
counters.

For interactive playback of separate lens tracks,
`PairedPreviewReader::for_playback` can cross an invalid compressed picture.
Each affected decoder restarts at its next keyframe and the reader resumes at
the next common presentation timestamp. This can leave a gap in the displayed
timeline. A timestamp mismatch in otherwise decodable tracks still raises an
error. Packed media uses the strict single-decoder path. Use
`PairedPreviewReader::new` for exact selection and export workflows.

On macOS, automatic preview decoding uses
`hardware::videotoolbox_decode_supported` to query `VTIsHardwareDecodeSupported`
before selecting VideoToolbox. Media hosts can use the same helper before
attaching their own decoder device. Unsupported codecs use software immediately,
while supported H.264/HEVC remain eligible for acceleration. The query runs once
per decoder opening, not per frame. Codec support is only a preflight:
stream-specific initialization, decoding or hardware-transfer failures still
retain the existing software recovery path. Other platform backends are
unchanged.

Continuous hosts may call `prefetch_next(cancel)` before rendering their current
pair. It starts one decode and host transfer on each existing lens worker, so
preparing the next CPU-readable pair overlaps processing the retained pair.
Repeated calls are idempotent; `next_pair` consumes the pending pair with the
same exact PTS checks. Seeks, cancelled reads and reader destruction drain both
replies. Packed inputs keep their synchronous single-decoder path. Prefetch
never changes retained source pixels or supplies an application playback clock.

For playback cadence or clock catch-up, `next_selected_pair(selection, cancel)`
accepts `paired::PreviewSelection`. Its nonzero `advance` counts actual next
pairs, then its optional `not_before: Duration` advances to the first pair at or
after that recording time. An available final candidate survives EOF; an initial
EOF returns `None`. This is the same selection as repeated `next_pair` calls,
including errors for skipped pairs with missing or mismatched lenses. Lens
synchronization uses exact native PTS; `not_before` uses the pair's microsecond
display timestamp. Every returned pair remains CPU-readable.

Selection preserves decoding dependencies but avoids hardware-to-host transfers
for additional discarded candidates. The one eager prefetched pair may already
have been copied. `decode_stats()` returns cumulative `PreviewDecodeStats`
without changing selection or adding per-frame logging:

| Counter                      | Meaning                                                                                                     |
| ---------------------------- | ----------------------------------------------------------------------------------------------------------- |
| `validated_pairs`            | Exact pairs accepted before selection, including skipped candidates.                                        |
| `materialized_pairs`         | Selected pairs returned with CPU-readable pixels.                                                           |
| `speculative_pairs`          | Completed eager-prefetch pairs consumed or drained, including discarded pairs.                              |
| `hardware_transfer_attempts` | Hardware frame transfers attempted on either lens worker, including speculative copies and failed attempts. |

Codec preroll is excluded. Prefetch counters become visible only after worker
replies are consumed or drained; discarding prefetch does not validate its pair.
Seeks retain cumulative counters. Software and packed paths have zero hardware
transfers, so `PreviewAcceleration::Auto` alone does not prove hardware use.

`RecordingFrameRenderer::render_continuous` uses a shared CPU pool capped at
four Rayon workers for seam preparation. Ordinary `render`, `render_strict`,
standalone `StitchPlanner` calls and file exports retain their usual scheduling.
This changes the interactive work budget only; prepared geometry and exact-pair
Save behavior are unchanged. No pool is initialized for Fixed stitching.

## Reusable exact-frame processing

Rust media hosts can retain a `FramePair` from either paired reader and borrow
it with `media::RecordingFrameRenderer::render`. The session accepts a
`RecordingSequence`, `StitchConfig`, output projection and cancellation flag; it
returns an owned RGB `PanoramaFrame`, actual `BackendReport`, and
`FrameRenderInfo`. The report includes resolved optics, warnings, and typed
calibration provenance (offset version/source, profile name and per-lens
polynomial normalization). Registry provenance remains available through
`profile::lens_profile`. These reports describe implemented evidence, not
physical-camera qualification.

The renderer neither decodes nor writes files. It borrows the original native
buffers without cloning or mutating them. Hosts retain responsibility for
pair/source association, scheduling, encoding, output publication and stale
preview checks. Session scalers remain on their owning processing thread.
`render` may retry an unpublished Auto frame on CPU after a typed GPU failure;
explicit GPU is strict. `render_strict` exposes processing failures so batch
hosts can roll back their owned outputs and restart the entire attempt. Existing
`Exporter` jobs retain whole-attempt fallback.

`render_with_stitch_plan` also checks that the recording has the same inspected
files in the same chapter and lens order as the retained plan. Matching paths
and presentation timestamps alone cannot qualify a replacement file. A fresh
inspection of unchanged files can reuse the plan. The renderer shares the input
identities across frames and performs the comparison in memory.

`RecordingFrameRenderer::preflight` validates every chapter's layout, decoder,
optics, motion, selected backend, output dimensions and required color assets
without creating outputs or requiring an HEVC encoder. An omitted projection
uses the config projection, then twice the decoded single-lens width by that
lens width. Hosts that will render should construct one session and call its
`prepare_all` method instead: it performs those same checks while retaining the
backend and loaded color resources for subsequent frames at the prepared size.
This avoids loading the AI models twice. Only the final chapter's motion stays
resident; earlier-frame requests replay preceding metadata. Failed or cancelled
preparation can be retried on the same session. The static `preflight` delegates
to this method and discards its session for callers needing reports only.
`inspect_frame_dimensions` performs cheaper layout-only inspection and reports
one lens's dimensions even for packed input. Its `FrameDimensions::scaled`
method resolves the native image path's even dimensions without upscaling.
Explicit panorama projections retain the SDK's existing ability to upscale;
applications can impose a no-upscale policy before calling it. Preview hosts can
skip `prepare_all` and let `render` prepare the requested chapter lazily;
exports must still preflight the entire requested scope before creating output.
Keep sessions alive across related requests to retain their motion, model and
GPU resources. Reapplying the same shared LUT (or `None`) does not invalidate
GPU frame allocations.

For an import panel, `inspect_motion_support` checks source timing and telemetry
without starting a decoder or GPU. `inspect_motion_support_for` accepts a
`MotionSelection` for the recording, inclusive times, half-open trim, exact pair
or single-chapter ordinal interval. `RecordingSequence::supports_scoped_motion`
identifies recordings that permit local recovery. Otherwise global continuity
still applies. Both paths check that the requested interval contains a source
sample and that an exact identity belongs to the selected chapter. A point in a
gap selects the first following pair, which may belong to the next chapter. Use
`MotionSupport::available_modes` to populate controls and `check` for a mode and
readout combination. Its `MotionUnavailable` result distinguishes algorithm,
telemetry, readout and disabled motion.

Required readout is checked first. On failure a global pass and, if needed, an
Auto pass distinguish missing coverage from corrupt timing.
`automatic_readout_error` reports when even Auto cannot prepare the selection.
Only adjacent chapter motion is retained. Defer this bounded telemetry work and
use cancellation between chapters.

Use `PairedReader::pair_before_time` to compare a decoded pair on its native
clock and `RecordingFrameRenderer::set_motion_frame` for the exact saved
identity. To redraw a paused preview, pass the acknowledged pair to
`PairedPreviewReader::seek_exact_pair`. It verifies the chapter and both native
timestamps, then positions the reader so `next_pair` returns the immediate
successor. An ordinary time seek may skip the displayed pair if its timestamp
rounded up. Check the renderer's backend report for the effective processor.

`InsvInspection::audio_track_count` counts declared audio handlers without
opening decoders; `RecordingChapter::audio_track_count` sums all simultaneous
inputs during their existing header inspection. Neither establishes audio codec
or packet validity.

`validate_color_metadata(metadata, conversion, require_sdr)` checks the camera's
I-Log/Dolby declarations without loading LUTs. Set `require_sdr` for panorama
output or enabled restoration; encoded PQ/HLG checks remain in actual preflight.
Pass the chapter inspection's metadata for two-file inputs. Its
`has_hdr_declaration()` and `has_unsupported_projection()` methods include the
companion. A valid Dolby value in field 212.8 remains positive evidence even if
another shooting-parameter declaration is malformed or conflicts. `Preserve`
bypasses LUT selection while SDR restrictions remain in force.
`UnderwaterColorOptions::validate_dimensions` checks settings, compiled feature,
size and frame rate without models or allocation. These lightweight checks do
not replace strict runtime/resource validation before export.

`media::NativeColorProcessor` supplies the color-only route independently of
calibration and stabilization. Its `preflight` validates all chapters and
resources; `requires_processing(chapter_index)` resolves I-Log before deciding
whether the host can retain its direct native encoding path. Underwater Off
alone does not bypass an active I-Log LUT. `process` returns two packed RGB
`LensFrame`s: resize without upscaling, source matrix/range conversion, I-Log
conversion, then underwater restoration. Requested native widths are rounded
down to even dimensions; zero-sized results are rejected. Native lens geometry
is unchanged: housing exclusion masks and motion only affect panorama rendering.
HDR/PQ/HLG sources cannot enter this SDR color correction path; uncorrected
native access remains independent of panorama restrictions.

Every selected still, including batch images and both native lenses, starts with
reset restoration history. Continuous video retains history within each chapter.
Motion history is separate: file preparation continues preceding chapter
telemetry, even for a first request in a later chapter. Backward seeks replay
metadata preparation with only the active chapter retained, rather than
retaining every chapter's large telemetry arrays. Cancellation is checked
between preparation, rendering and inference operations; a single inference call
is not interruptible. Downscaled previews can differ photometrically from
full-size stills and continuous video because adaptive color depends on image
resolution and processed-frame history.

The renderer, chapter preparation, native RGB conversion and restoration stages
are shared with existing still/video exports. Video retains original audio
handling and GPU YUV output when underwater restoration is disabled.

These borrowed-FFmpeg-frame sessions are Rust host APIs. Python's existing file
export functions use the same rendering internals; the Python wrapper does not
expose native `FramePair` ownership or these session types.

## File export and calibration

`Exporter::from_sequence` stitches a validated `RecordingSequence` through one
renderer and MP4 writer. `preflight_video` validates the implemented options for
every chapter without writing files. `ExportEvent::EncoderSelected` reports the
opened encoder and copied audio count. `AudioPolicy::Copy` preserves compatible
AAC/ALAC packet payloads on the shared video timeline, with complete-packet
cuts; `Drop` omits audio. See [sequence stitching](sequence-stitching.md) for
preflight, chapter motion continuity, clipping, unsupported layouts and
qualification.

GPU export supports direct YUV420P and NV12 uploads and can return encoder-ready
8-bit YUV420P. For 10-bit video it uploads YUV420P10 or P010 and returns packed
RGB10 for conversion to the selected encoder format. Other layouts use CPU RGB
conversion before upload. GPU readback remains synchronous.

`ResolvedCalibration::lens_geometry` is resolved once. CPU and WGSL consume the
same half-FOV and blend angle, while per-unit intrinsics/extrinsics remain from
the chosen offset. Recorded blend metadata takes precedence over a registry
fallback. Camera recognition covers X1-X6; this does not claim every
camera/codec/accessory combination is release-qualified.

`ParsedLens::polynomial_projection` holds shared V1/V2 radian coefficients,
dimensionless focal scale and `PolynomialCoefficientSource` provenance while
retaining raw native fields. Parsing prepares valid polynomials; after changing
native coefficients, model or lens ID, call `refresh_polynomial_projection()`.
`NormalizedPolynomialProjection::validate()` checks its numeric domain;
`ParsedLens::validate()` also verifies consistency with the native fields. Older
serialized lenses without the optional prepared field remain inspectable and
need a refresh before rendering. CPU and GPU reject invalid or stale
normalization before producing output. See [calibration](calibration.md).

`BundledAssetProvider::manifest()` returns the validated manifest for the 48
embedded Insta360/Studio payloads. `BUNDLED_MANIFEST` exposes its original JSON,
and `BundledAssetProvider` loads payloads without filesystem access.
Applications can continue to supply directory or in-memory providers.

`media::resolve_chapter_calibration` resolves recorded optics first. A supported
ambiguous guard or housing declaration can trigger a bounded
[image comparison](housings.md#image-based-resolution). This call accepts a
cancellation flag. Successful estimates carry `OpticalEvidence::ImageAlignment`.
Metadata inspection alone never decodes video to infer these values.

`ModelBundle::load_verified_for` applies `Disabled`, `Automatic`, or `Required`
policy after camera/lens/target compatibility selection. It validates byte
length and SHA-256 before returning a `VerifiedAsset`. OpenCV SVM XML can be
parsed and its linear decision function evaluated for an already-preprocessed
feature vector; image preprocessing and classifier availability remain outside
this API.

`AssetCompatibility::qualification` records test history. Empty compatibility
dimensions are wildcards. Declared camera, lens and target restrictions apply
independently of test coverage. `load_verified_group_for` returns only a
complete verified group.

`MediaCapabilities` reports whether GPU support was compiled, discovered adapter
descriptions, an unavailable reason, and HEVC encoder names. Adapter discovery
means a compute provider exists; it is not a claim that the adapter, driver,
camera profile, and codec combination has passed release qualification.
`ExportResult::backend` records the requested and selected stitch renderer and
adapter/fallback information.

### Selecting and publishing exports

`Exporter::export_frames` and `Exporter::export_video` select their output
directory before dispatching a worker. The same `staging::DirectoryPlan` binds
both attempts of an automatic GPU retry. It records existing ancestors and
creates missing components exclusively after media preparation. Relative paths
keep their original spelling. Substitution of an ancestor, a redirected link or
occupation of a planned missing component fails the operation.

To include input discovery and application preflight in that interval, pass a
`staging::DirectoryPlan` to `Exporter::export_frames_to` or use
`media::VideoDestination::new` with `Exporter::export_video_to`. The CLI and
Python adapters select both kinds of output before inspecting the recordings. A
Python background job still reports a selection error through its job result.
The movie path must end in a file name. Plan a sibling image folder with
`destination.directory().child("frames".as_ref())?` before moving the
destination into the exporter. Keep the returned plan and call `prepare()?` when
image processing starts. Passing a checked path back to a selection constructor
would lose the original ancestor checks.

The exporter flushes each image encoder's buffer, syncs the reserved file and
seals it before publication. Each final name must be vacant. A failed or
cancelled attempt rolls back its own unchanged images until the group commits.
Other processes can see individual files during this interval. The SDK checks
cancellation between final image checks and before releasing rollback. Its
reported elapsed time includes this verification. The diagnostic capture example
seals and publishes each PNG and its final report independently.

A sibling `<output>.insta360-rs-part` is working storage for the movie. Wait for
a successful job result before consuming the requested file. The HEVC encoder
must drain through EOF. Both stitched movies and remuxed original streams use
one seekable writer adapter that writes the trailer, flushes and checks FFmpeg's
buffered I/O, closes the muxer and recovers exclusive ownership before sealing.
A retained stream handle can delay closure. If the adapter cannot recover its
writer, it refuses publication. The final movie name must still be vacant,
including after a competing export.

`ExportJob::wait_with_video()` returns the report and a `PublishedVideo`
together. Its `file()` borrows a read-only cursor opened before publication,
positioned at the start of the encoded MP4. Replacing the name while the caller
collects the result cannot redirect that cursor. Call `verify()?` before and
after consuming the movie to detect changes to the directory selection, file
identity, length or modification time. This avoids rereading large movies. An
edit preserving all these attributes can go undetected. Use `wait()` for frame
jobs or whenever the report alone is sufficient.

Standalone sampling of an existing movie starts with
`PublishedVideo::open_existing(path)`. This selects a regular file for reading.
It cannot publish, overwrite or delete it. Keep the reader across segments and
decoder retries and verify it again after the final progress callback. When
continuing an export, keep the original reader returned by `wait_with_video()`
so a new selection cannot adopt a different MP4.

The Rust-only [output ownership API](architecture.md#output-ownership) describes
the consuming lifecycle and migration from `StagedFile`. Keep rollback armed
through fallible registration and propagate errors from the final
`verified.commit()?` call. The CLI and Python calls retain their result formats.

Both stitched exports and original stream readers propagate demuxer and file
read errors. Decoded previews and stitched exports reject frames that FFmpeg
marks corrupt, while encoded packet access preserves the original corruption
flags for inspection. Decode allocations have a 128-megapixel limit, and CPU
conversion checks allocation and scaling results before accessing output planes.

Sampled image ranges calculate each target independently from its ordinal and
milliframe rate, rounding to the nearest microsecond. This prevents cumulative
timestamp drift during long recordings. A range includes its end only when the
end lies on its sampling grid; at most one million targets are accepted.

## Original streams and component extraction

Sequence extraction emits continuous camera/audio copies and one consolidated
`metadata/` tree with calibration, container, ExtraInfo, decoded metadata and
stream categories. Each category has an indexed payload combining all source
inputs; no per-part directories are published. The sequence manifest uses schema
3 with explicit artifact byte ranges, while recording metadata uses schema 2.
`metadata/metadata/recording.json` retains changing settings over timeline
intervals; adjacent motion/exposure sidecars use supported recording-relative
timestamps and explicitly identify unsupported clock mappings. Original binary
records and packet indexes remain recoverable without fabricating a combined
proprietary format. The ordinary `extract` and `extract_controlled` per-input
layout is unchanged. See [extraction](extraction.md) for the artifact and offset
contract.

The `media` feature also exposes `MediaSource`, `MediaStream`, and `extract`.
These operations do not construct an `Exporter` and do not require camera or
calibration validation. `MediaSource::open(InputSet)` enumerates file-backed
streams; each stream opens independent encoded-packet or decoded-video readers.
Readers support seeking without producing intermediate files. Original packet
payloads retain their codec configuration and signed timestamps; explicitly
decoded frames are tightly packed RGB24.

`extract(&InputSet, output_dir)` synchronously writes all demuxed stream
packets, timing indexes, side data, codec parameters, container metadata,
ExtraInfo, and individual records. Compatible video/audio tracks get additional
playable copies without re-encoding. It returns `ExtractionReport` with absolute
file paths, counts, and warnings. To bind the target before input discovery,
construct `extraction::ExtractionDestination` and consume it with `extract` or
`extract_sequence`. Use a vacant name for portability. Replacing an empty
directory requires filesystem support. See
[stream access and extraction](extraction.md) for the complete API examples and
manifest/path contract.

## Error contract

Malformed or truncated input returns `Error::InvalidMedia`. Missing recorded
calibration and unavailable accessory conversions are distinct from an
unsupported camera or an optional backend that was not compiled. Export never
silently changes optical setup or stabilization. Explicit `Cpu` and `Gpu`
requests never change backend; `Auto` follows its documented GPU-first,
whole-job CPU fallback contract and records the selected renderer in
`ExportResult::backend`.

The error enum and enums marked `#[non_exhaustive]` require a fallback arm. Data
structures are serializable where that is useful for CLI or IPC boundaries. Core
geometry and motion APIs use library-owned values, and `wgpu` types remain
private. With `media`, `FramePair` exposes FFmpeg-owned video frames and native
timestamp rationals; `FramePairIdentity` retains those rationals, and
`PairedReader::take_audio_packets` returns original FFmpeg packets. These native
Rust interfaces are not exposed by the Python package.

## Ownership

`InputSet` owns normalized input paths. `InsvReader` works with any
`Read + Seek` source and bounds record allocations. Stitching's RGB8 image
buffers and `MediaSource` RGB24 previews are owned and tightly packed. Native
`FramePair` buffers instead retain their decoded pixel format and plane strides;
consumers must inspect those properties when accessing their pixels.

`StitchConfig::color_conversion` defaults to `ColorConversion::Auto`, which
selects the matching X5 or X6 LUT for explicit I-Log metadata. `Preserve`
disables the transform. `ILogToRec709` selects it for unmarked I-Log inputs from
those cameras. A request to convert without a matching profile fails with
`MissingCapability`. GPU callers can also set a table directly through
`GpuStitcher::set_color_lut`. See [runtime asset usage](asset-usage.md) for
metadata precedence and scope.

`StitchConfig::color_plus` and `StitchConfig::deflicker` default to false. They
enable adaptive color and temporal exposure smoothing independently on RGB8
media renders with the `ai-stitching` feature. A single frame can use ColorPlus.
Deflicker requires adjacent frames for correction. See
[processing order and reset rules](asset-usage.md#colorplus-and-deflicker).

HEVC output declares limited (MPEG) range on the encoder and submitted YUV420
frames for both RGB conversion and direct GPU YUV. Range describes the encoded
sample levels independently of color conversion; Rec.709 primaries and transfer
metadata are still applied only after that conversion, so preserved I-Log is not
mislabeled. This makes the existing limited-range pixel contract explicit
without adding a pixel conversion or changing acceleration policy.

## Housing and underwater APIs

`StitchConfig.optics` holds an `OpticalConfig` with independent `Housing`,
`Environment`, `LensAccessory` and `MountingAccessory` choices. Each defaults to
`Auto`. Pass `&config.optics` directly to the calibration resolver. Explicit
components override detected components. Incompatible combinations fail with
`ConflictingOptics`. See the
[migration guide](housings.md#migrating-existing-configurations) for the Rust,
Python and serialized configuration changes.

`CalibrationResolver::inspect_metadata_optics` reports detected choices and
ambiguity without requiring a supported render model. `MediaInfo.optics` exposes
that bounded inspection; resolved calibration and exports retain
`OpticalResolution` including requested/effective values and source/target IDs.

`profile::physical_curve` and `profile::physical_curves` exposes exact recovered
physical coefficients; `profile::housing_references()` preserves additional
official references and explicit limitations. The executable registry generates
the [housing catalog](housing-catalog.md) through the `housing_catalog` example.
Its test checks the documentation equals the code-generated table.

`UnderwaterColorOptions.style` takes an optional `UnderwaterColorStyle`. With AI
enabled, an omitted preset selects A. To select C, use
`style: Some(UnderwaterColorStyle::C)` in Rust, `style=UnderwaterColorStyle.C`
in Python or `--underwater-style C` on the CLI. Use `UnderwaterColorStyle::ALL`
in Rust to enumerate the presets in display order. The saved style identifiers
0, 1, 2 and 3 still correspond to A, B, C and D. Unknown identifiers fail during
deserialization. Supplying a style or strength while restoration is off fails
validation.

`underwater::UnderwaterColorSession::prepare` accepts options, dimensions,
rational frame rate and an `AssetProvider`. `process_rgb8` operates in place on
packed RGB8 and a finite timestamp; `reset` clears temporal history while
retaining prepared resources. AI requires `underwater-ai`, CMake and a C/C++
compiler for its Cargo-owned native build. The pinned MNN 3.6.2 adapter prefers
Metal on macOS and Vulkan on Linux/Windows, with high precision and CPU fallback
when GPU initialization is unavailable or an operator is unsupported. This
inference selection is independent of `ProcessingBackend`, which controls
stitching. Execution errors remain errors.
`UnderwaterColorSession::inference_backends()` returns `None` for Off or the
feature/preset main backend names for AI, in that order.
`SeamModel::inference_backend()` reports the seam model's main backend. Names
are `cpu`, `metal` or `vulkan`; unsupported operators may still use CPU. Off is
the default and does not load assets. Invalid frame lengths/timestamps fail
before mutating pixels or state. See [housings](housings.md) for limits,
defaults and source evidence.

## Continuous preview rendering

`NativeColorProcessor::process_continuous(pair, width, cancel)` and
`RecordingFrameRenderer::render_continuous(pair, projection, cancel)` process
borrowed exact pairs for a continuous preview. They neither decode nor seek.
Each native lens retains an independent restoration session; the second lens
session is allocated only when continuous processing is used. Panorama
processing retains its own history alongside reusable projection resources.

Call `reset_continuous()` before a seek or other source discontinuity. Both
renderers automatically reset for non-increasing PTS, chapter or output-size
changes, and failed/cancelled continuous frames. Reset retains loaded models and
working buffers. Typed Auto GPU fallback resets the unpublished frame's color
state before CPU retry. The existing `process`, `render` and `render_strict`
methods continue to produce independent still images; file export's existing
reference processing policy is unchanged.

Output dimensions are per-call inputs to these retained renderers. Adaptive
preview resizing keeps verified restoration assets, AI model sessions and fixed
inference tensors. Dimensions are validated before changing the active session,
and the first resized frame starts with fresh temporal state. Hosts should keep
a renderer when only preview size changes and recreate it when processing
options change.

The new `UnderwaterColorSession::process_rgb8_continuous` uses source PTS and
frame rate to advance temporal smoothing and AI inference intervals across
frames omitted from preview presentation. AI retains its 10-source-frame LUT and
60-source-frame feature intervals, performs at most one update per presented
frame, and adjusts LUT smoothing for elapsed source time. The existing
`process_rgb8` keeps per-processed-frame reference behavior. Changing policy or
resetting the session clears history. Reduced-resolution preview and dropped
frames can still produce different color from full-resolution export.

Tests compare native output with independent lens sessions, panorama output with
a separate restoration session, retained history with independent stills,
reset/policy behavior, skipped-frame smoothing and AI update cadence. Existing
reference-image and file-export tests remain required. These checks establish
temporal ownership and timing contracts; they do not establish 4K60 throughput,
physical-GPU performance or real-camera visual qualification.

## Capture metadata and V2 recordings

`InsvReader::inspect` and `metadata` expose V2 and V3 format-2 JSON in
`InsvMetadata::json_metadata` and the optional V2 gyro envelope range in
`v2_gyro`. V2 has no indexed records. JSON keys remain descriptive.

Use `InsvMetadata::profile_entries()` to iterate individual field-145 children
in wire order, including unknown and repeated names. Each entry borrows its
payload from `profile_extensions`. A recognized group-2 scalar is descriptive.
Existing probe clients can continue using the unique `optical_profiles` list.

The [capture field registry](INSV_FORMAT.md#field-registry) describes the
supplemental capture settings and the distinction between a declaration and a
supported processing path. `requires_rate_mapping()` flags retiming evidence.
Use `InsvInspection::supports_realtime_clock()` to check eligibility across the
full metadata and record inventory before using a real-time mapper.

## X4 recording access

`InsvMetadata::capture_details()` exposes supplemental protobuf declarations;
component and sequence archives include the same structured capture details. See
[capture field definitions](x4-metadata.md). Frame selections by index retain
their original ordinal in output names. Matching native presentation tables
enable random access to later intact groups of pictures. An unavailable sample
produces an error and rolls back that operation's output.
`media::inspect_motion_support_in_range` reports support for a bounded
selection.

`RecordingSequence::supports_scoped_motion()` identifies a candidate sequence;
`RecordingFrameRenderer::set_motion_range` applies the requested interval for
interactive rendering. Preparation verifies its timing and available IMU
coverage. `motion::profile::CameraMotionProfile` identifies the applicable IMU
profile. See [stabilization](stabilization.md) for the sensor-mode constraints.

## Photogrammetry observations

`PairedReader::frame_sources(&FramePair)` returns `[FrameSource; 2]` in lens A/B
order. Each descriptor carries the actual chapter `input_index`, container
`stream_index` (not a video ordinal), and optional packed-source pixel crop
`[x, y, width, height]`. Call it while the pair's chapter is active, before
advancing into another chapter. `FramePair` and its stable identity are
unchanged. Decoder fixtures cover audio-first containers, reversed lens order,
paired lens files and packed video.

`media::ChapterMotionMetadata` exposes exposure-centered unsmoothed attitude and
normalized full-rate samples without preparing a renderer. It reuses the
renderer’s exposure-clock mapping and sensor-axis conventions. It permits
partial motion coverage: a telemetry gap greater than 100 ms starts a new
attitude segment, and a frame outside qualified coverage returns an error
without discarding good observations elsewhere in the chapter. Rendering
requires complete coverage of the requested interval.

Pass the preceding chapter to continue a verified sensor run. Repeated camera
rows must agree in both directions, including every interior timestamp. Each
lens must advance past its preceding final exposure center. Capture bounds keep
their signed clock origin when a previous sensor sample anchors the next
chapter.

`capture_timing(lens, pts_micros)` returns the mapped exposure time, duration
and adjusted IMU query time even when a run cannot initialize gravity. Its
optional `imu_segment_id` identifies continuous raw coverage. Use matching raw
IDs for preintegration. Fused pose differences use matching
`MetadataMotionObservation.motion_segment_id` values. Both are opaque IDs scoped
to the recording. Independent attitude segments each establish a new heading.
The exposure record supplies shutter duration. On decoder-clock recordings, the
SDK maps video PTS relative to the recorded first-frame camera time.
Exposure-file recordings use the matched record timestamps. Decoder-clock
queries require both video and shutter coverage. If the last shutter is missing,
earlier covered video frames and normalized source IMU remain available.
Cross-chapter motion starts independently when the adjoining capture endpoints
cannot be checked. Missing IMU ranges or malformed IMU calibration leave
qualified capture timings available and are reported by `source_error()`.

The timing result identifies the physical input and vendor exposure record. It
marks record 4 as shared only when that record serves both lenses in one file.
`InputSet::selected_pairs` can also recognize
[renamed simultaneous lenses](recording-sequences.md) in an explicit selection.
For a simultaneous `_00_`/`_10_` pair the primary file qualifies A. The
companion clock and its link to the body IMU have no qualified model. B timing
and attitude queries return a missing-capability error. The primary file's raw
IMU observations remain available. `readout_for_lens(lens)` returns the sweep
for a lens with a qualified clock. `readout()` covers both lenses. Frame clocks
and readout follow the camera and capture qualifications in
[stabilization](stabilization.md).

`source_sample_runs()` returns normalized physical observations for each
unambiguous raw run. The adjacent-chapter integration anchor is excluded. Actual
duplicate camera records remain observable for source accounting. Timestamps are
relative to the signed `camera_origin_micros()`. X4 can retain usable runs on
either side of a damaged or ambiguous clock range. A lone sensor row after a
clock reset also reserves its timestamp and can split a competing run. Those
runs carry distinct IDs. The byte-for-byte gyro payload preserves every input
row. `source_coverage_complete()` reports whether one intact run covered the
source. `source_error()` describes failures leaving only capture timing
available. A chapter has at most 4,096 retained run descriptors and shares one
fusion pose budget across its runs.

The first independently initialized segment uses available first-capture
pre-roll up to two seconds and a minimum initialization search of 250 ms. The X4
profile can extend that search to four seconds within the same run when its
ordinary window fails. `segments()` exposes the retained coverage and gravity
initialization outcome. `readout()` returns the file-qualified sweep direction
and duration in seconds.

Angular velocity and acceleration are linearly interpolated at the exposure
center; attitude uses spherical interpolation through its quaternion track.
Acceleration magnitude error is computed from the interpolated acceleration
vector. Exact sample times retain the recorded values; observations neither
extrapolate nor interpolate across a telemetry gap. Gravity support counts are
limited to the current continuous segment and are diagnostic heuristics, not
calibrated uncertainty estimates. Verified chapter continuation retains the
preceding 250 ms of gravity-acceptance history, including through short
chapters, without replaying attitude fusion. Overlapping timestamps count once;
gaps and independently initialized segments do not inherit that history.

`motion::preintegration::ValidatedMotionTrack::new(&samples)` validates finite
measurements and strict timestamp ordering once in O(n). Its `sample_at`,
`preintegrate` and `preintegrate_cancellable` methods reuse that validation;
interval integration performs binary searches and visits only its participating
samples. Construct one track before a batch of intervals. The compatible free
functions `preintegrate` and `preintegrate_cancellable` validate the full
supplied slice on each call. Specific-force integrals exclude gravity and
initial velocity and must not be interpreted as absolute position or velocity.
Angular travel, acceleration extrema, RMS departure and norm-rejection duration
use the linearly interpolated measurements clipped to the requested interval.
Scalar integration splits at interior norm minima, retaining rate reversals;
threshold crossings determine rejection duration. Bounded adaptive quadrature
integrates norm and squared departure directly, preserving precision near 1 g.
Quaternion and specific-force vector integration keep their existing midpoint
substeps. Regression cases cover submillisecond clipping, reversing rates,
interior minima, threshold crossings, near-constant force and interval
splitting.

`calibration::metashape::fit_metashape` sets its legacy `xml` only after
independent-grid projection validation. Support is defined in the resolved
source canvas, then scaled into the output image; nonuniform resizing therefore
produces an ellipse, not an artificially smaller circle. Validation includes the
optical center and 48 azimuthal support boundaries. Results distinguish the
declared FOV from the maximum evaluated angle, and report the output support
ellipse, boundary count and sample counts in eight angular sectors. The support
is the source canvas’s inscribed circle intersected with the native angular
domain; no user mask is changed. RMS and maximum errors measure projection
transfer, not physical underwater calibration accuracy. The legacy
`lens_type = 0` synthetic renderer uses a different Y-axis convention and is
explicitly unsupported by this transfer API; synthetic qualification fixtures
must use the native projection model.

The additive `MetashapeFit.initialization` provides `status`, `xml`,
`requires_refinement` and `reason`. Status is `validated` for a strictly passing
fit that also passes the numerical guard, `approximate` for a numerically usable
strict rejection, or `unavailable`. Approximate candidates require refinement;
there is no RMS/maximum pixel cap for initialization. The guard checks finite
parameters and projections, positive focal/affine focal terms and a positive
definite radial/tangential Jacobian on both fitting and validation grids,
including optical center and support boundaries. This is sampled local
nonfolding evidence, not global invertibility. Both XML paths require this
numerical guard, including when a folded native projection fits exactly.
Projection residuals remain available for rejected fits. The `initialization`
field is skipped when serializing the legacy fit diagnostics and can be
serialized separately. Applications should write candidate XML separately from
strictly validated XML and retain both decisions.

`container::decode_metadata_record` parses an archived format-1 payload without
opening a video. These APIs reuse the camera clock, optical resolver and motion
conventions described in the calibration and stabilization documentation.
