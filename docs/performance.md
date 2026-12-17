# Performance

## Processing performance boundaries

GPU projection, seam analysis and underwater restoration are separate stages.
The renderer applies the AquaVision integer LUT on GPU and reads back only a
224×224 analysis image when its neural session needs an update. The final
RGB/YUV output is still read back; native decoder-surface import is not implied.
See
[restoration architecture](housings.md#gpu-pixel-processing-and-cpu-fallback).

MNN uses high precision for neural inference. On Metal, the SDK disables
per-session kernel timing so independent sessions use the same convolution
selection. Different winning kernels can change rounding near an integer LUT
boundary. This keeps GPU inference active and trades the search for the fastest
kernel for repeatable results. The sequence export tests compare every RGB byte
on fresh, backward and repeated still requests with restoration both off and on.
Vulkan keeps its existing tuning policy.

Seam analysis shares image pyramids, caches integer reference gradients,
combines chroma support/interpolation, and prepares grayscale/validity in one
pass. Parallel aggregation owns separate output rows and preserves each pixel's
scalar accumulation order. Dense gradient caches add bounded memory, while
removal of full projected-sample intermediate arrays reduces the larger
temporary allocation. Dense Jacobi neighbors use an exact integer lookup,
preserving the original confidence multiplication/division and signed-zero
normalization. Image indexing avoids modulo for interior columns while retaining
azimuth wrapping. Full scalar reference regressions cover the five refinement
passes and boundary cases.

The ignored `benchmark_aquavision_phases` and
`benchmark_integer_lut_application` tests report model/preprocessing/LUT costs
and compare CPU thread budgets. Each neural budget must run in a fresh process
with its effective MNN count checked; the process-global pool cannot grow after
initialization. The ignored `benchmark_dense_integer_neighbors` alternates the
scalar and integer samplers over the same field without asserting a timing
bound. Use the consuming project's normal native bootstrap and explicit
dev/release benchmark profile. Run native measurements serially, record
competing work, retain source/output dimensions, and measure feature
combinations on advancing frames. A same-pair stitch loop does not establish
interactive playback FPS or actual webview presentation.

## Probe path

Inspection reads ISO-BMFF headers, the `moov` hierarchy, the fixed trailer
header/index, and the small metadata record. It does not scan or map the video
payload. I/O depends on the box hierarchy and the size of the selected metadata.

Proprietary record reads are explicit and capped. The caller can inspect record
descriptors before choosing to allocate gyro, exposure, thumbnail, or other
payloads.

## Media path

The selected-frame exporter demuxes once, lets each FFmpeg decoder use frame
threading, retains at most 64 unmatched frames per track, and stitches output
rows with Rayon. Only requested synchronized frames enter the stitcher and
encoder. Timestamp selections seek both tracks with one demuxer seek.

At 5.7K, RGB decode buffers and one panorama require hundreds of megabytes at
peak. Callers should bound concurrent jobs based on memory, not only CPU count.
Multiple recordings can be processed concurrently, while one recording should
retain a single demux order to preserve deterministic track synchronization.

The CPU implementation evaluates projection math per output pixel. Radiometric
correction uses two deterministic overlap passes sampled every eight panorama
rows. Two-band blending takes another 25 samples per lens where both lenses
contribute. Single-band blending skips those filters and retains exposure
matching, detail weights and housing masks.

The opt-in `wgpu` renderer now moves radiometric estimation, projection,
sampling, mask/seam evaluation, blending and video RGB-to-YUV420 conversion to
GPU compute. It uploads decoded YUV420P and 8-bit NV12 directly; NV12 uses R8
luma and RG8 interleaved chroma textures with decoded row strides. This avoids
full-resolution RGB conversion and scalar RGB-to-RGBA packing for
hardware-decoded preview frames. Source surfaces still transfer to CPU memory
before upload; this is not native GPU surface sharing. For
[10-bit SDR video](sequence-stitching.md#video-precision), the renderer uploads
P010 and planar YUV420P10 byte pairs directly. The packed RGB10 panorama
requires four bytes per pixel on readback and a CPU conversion to the selected
encoder format. Image and 8-bit exports retain the CPU `swscale` RGB fallback
for P010.

CPU lens and stream readers configure FFmpeg's RGB scaler with the decoded
matrix and effective color range. The scaler uses the ordinary planar YUV layout
for full-range JPEG pixel format aliases and reads the decoder’s original planes
and strides. Changes to the effective range rebuild the cached converter.
Consumers of native frames can use `stream::scaler_input_format` and
`stream::scale_video_frame` for the same layout and range handling.

Packed RGB inputs, including the result of that fallback, upload as unchanged
RGB24 bytes into reusable storage buffers. A GPU pass expands them into sampled
RGBA8 textures with opaque alpha. There is no full-source CPU pixel-packing
loop: CPU work copies contiguous bytes and pads at most three trailing bytes.
Uploads use row strips bounded by the device storage limit; each strip is
submitted before the next write reuses its buffer. The final stitch waits by
queue order, without CPU waits between strips. Pending wgpu staging copies can
span several strips within the current frame; the final frame wait prevents them
from accumulating across frames. This preserves P010 conversion semantics; it
does not add direct high-bit-depth texture support.

RGB still/preview readback uses a GPU byte-packing pass: four quantized RGBA
pixels become three RGB24 words, followed by one bulk CPU copy. This removes
per-pixel Rust packing from the readback path, including unoptimized development
builds, without changing color rounding or restoration input. The final partial
block is padded only inside the GPU buffer; public RGB8 has no padding. The
packed output/readback buffers are shared by the selected RGB or YUV output
mode, and frame-size-dependent GPU resources are cached and reused. Reapplying
the same shared color LUT or leaving it disabled preserves that cache. Hosts
should retain preview renderers across view changes rather than reconstructing
their mask, motion and color state for each frame.

Adaptive preview sizes also reuse restoration preparation. AI models consume
fixed 224×224 and 256×256 tensors independently of preview dimensions, so a
resize updates source dimensions and history while retaining model sessions,
verified style data, LUT storage and all inference allocations. This avoids
model/asset preparation during each adaptive tier transition. It does not remove
inference or per-pixel restoration work from displayed frames.

Source housing masks are prepared at decoded lens resolution even for a small
panorama preview. The fixed-point distance transform uses separate forward and
reverse row scans with fixed interior neighbors, avoiding repeated coordinate
checks without changing contour or feather values. Border handling remains
clipped, and scratch storage stays proportional to the original image size,
including one-pixel-wide inputs. Random rectangular-mask equivalence tests and
an independent shortest-path reference verify the optimization. This removes CPU
overhead from initial preparation; subsequent requests reuse the prepared mask.
When both lenses need a housing mask, the caller prepares one while a single
scoped helper thread prepares the other, after checking the combined
64-megapixel limit. Bare and single-mask inputs stay serial; a helper startup
failure falls back to serial work. The shared cache lock permits only one
preparation, and the helper wait does not steal tasks from a caller's Rayon pool
(which could deadlock on the same cache lock). The temporary raster, distance
and output fields can overlap at up to nine bytes per combined source pixel (576
MiB at the limit); final cached masks use four bytes per pixel. For two 3840²
masks this can add about 70 MiB of peak scratch compared with serial
preparation. Failed preparation leaves no cached partial pair and preserves the
first lens's error. Downscaled previews still incur full-resolution source-mask
and upload costs.

For planar 8-bit and NV12 textures, mask upload also marks 16×16 tiles where all
weights equal one, including a two-pixel halo for both chroma sitings. Each
marked tile skips mask interpolation and chroma support reconstruction.
Feathered and excluded regions keep the exact per-tap tests. These optional bits
add 7,200 bytes per 3840² mask. A mask that would exceed the device binding
limit uses the original sampling path. RGB and 10-bit textures retain their
original explicit interpolation.

GPU preparation validates source texture dimensions, storage-buffer sizes,
dispatch counts, and representable shader parameters. Allocation and binding
errors return typed GPU failures before caching resources, allowing callers to
apply their configured fallback. CPU panorama allocation is fallible as well;
arithmetic or address-space limits return an error. These checks do not replace
the caller's memory budget for concurrent exports.

The current GPU path blocks after every submission for readback. Video YUV is
copied from the mapped readback into an FFmpeg frame. Export decoding is
software; random-access previews have a separate hardware-decoding policy.
Native codec surface sharing is not implemented. These synchronization and
transfer costs can dominate smaller outputs, so adapter discovery or successful
shader tests do not establish an end-to-end speedup.

## Stabilization preparation and readout cost

Enabled stabilization expands bounded BMFF timing tables and integrates the full
recording's IMU once per export attempt, including pre-roll. This makes a sought
frame's heading independent of the chosen export range. Memory and preparation
time grow with telemetry duration; the pose cap is five million and queries use
binary search. Short exports still pay this preparation cost.

Sensor correction uploads at most 129 unit quaternions per lens (4,128 bytes
combined as f32). GPU storage is reused between frames. Each lens projection
uses at most eight source-coordinate refinement iterations, with early exit at
0.05 source pixel movement. CPU/GPU radiometry uses the same sensor correction.
The disabled path keeps a single projection; there is no CPU panorama detour for
GPU readout correction.

For each lens, expand its calibrated field of view by the largest rotation
allowed by the readout table. Below 90° the shortest arcs remain in the same
quaternion hemisphere and interpolation stays inside that bound. Larger
rotations disable rejection for that lens. A small outward allowance covers
rounding and the omni model keeps its existing FOV tolerance. Reject rays
outside this cone before solving for capture time. On the sphere centered on the
first lens, the intersection can only extend from the axis separation minus the
second radius to the first radius. Both color passes round out to the original
sample grid and preserve summation order.

The GPU compiles sampling pipelines on first use for RGB, planar 8-bit, NV12 or
10-bit input. Each family shares its two radiometry pipelines across blends and
retains at most two stitch pipelines. Resizing reuses the programs. Ten-bit byte
order and chroma layout stay independent for each eye. NV12 reads both chroma
channels from the same filtered texel.

## Measuring stitch performance

Use a fresh output directory per run and a release build. For example, from the
SDK root with FFmpeg configured, measure a repeated decoded pair with

```sh
INSTA360_STITCH_INPUT="$PWD/tests/fixtures/recordings/insta360-x4.insv" \
INSTA360_STITCH_OUTPUT="$(mktemp -d)/capture" \
INSTA360_STITCH_TIME=0.5 INSTA360_STITCH_WIDTH=7680 \
INSTA360_STITCH_MODES=off INSTA360_STITCH_BACKENDS=gpu \
INSTA360_STITCH_STABILIZATION=auto INSTA360_STITCH_ROLLING_SHUTTER=auto \
INSTA360_STITCH_SEAM_BLEND=auto INSTA360_STITCH_TIMING_ONLY=1 \
INSTA360_STITCH_GPU_TIMING=1 INSTA360_STITCH_WARMUP=10 INSTA360_STITCH_SAMPLES=60 \
cargo run --locked --release --features media,gpu,underwater-ai,ai-stitching --example stitch_diagnostics
```

`INSTA360_STITCH_ROLLING_SHUTTER` accepts `off` (the diagnostic's historical
default), `auto` and `required`. The SDK defaults to automatic correction.
`INSTA360_STITCH_SEAM_BLEND` accepts `auto`, `single-band` and `two-band`.
Timing-only runs omit diagnostic images. The JSON includes the decoded formats,
projection, resolved blend, warnings, RGB SHA-256 and repeated-frame equality.
Verify the selected backend and inspect errors before aggregating samples.

`RecordingFrameRenderer::new_with_gpu_timing` requires the explicit GPU backend.
It requests optional timestamp queries. `gpu_timings()` returns the sum of four
radiometry pass durations, stitch time and optional packing time. The report
uses `null` for unavailable measurements and an empty array when no GPU timing
was requested for a backend. The normal renderer requests no queries. Timing
data shares the existing readback and device wait. GPU pass times exclude
transfers and underwater processing. Warm wall times include rendering and
readback, exclude decode, checksums and PNG output, and should also be measured
with timestamps disabled. Use advancing frames to measure playback separately.

### Repeated-pair measurements

On Apple M5 Ultra with Metal, the command above decoded the source pair at
500,500 µs. The table shows median / nearest-rank p95 wall time in milliseconds
at 7680×3840. Three release processes per cell alternated between the previous
renderer and the optimized renderer. Each discarded ten warmups and measured 60
renders without timestamp queries. Both builds used the same diagnostics and
blend controls. Every matched pair had identical RGB SHA-256, and repeated
renders were byte-identical. Each row keeps settings fixed.

| Fixture | Sensor correction | Blend         | Before          | After           |
| ------- | ----------------- | ------------- | --------------- | --------------- |
| X4      | Auto              | Auto (single) | 11.625 / 11.811 | 6.463 / 6.656   |
| X4      | Auto              | Two bands     | 13.597 / 14.139 | 7.503 / 7.707   |
| X4      | Off               | Auto (single) | 7.833 / 8.752   | 5.599 / 5.750   |
| X5      | Auto              | Auto (two)    | 16.375 / 16.516 | 10.034 / 10.203 |
| X5      | Off               | Single band   | 10.375 / 10.575 | 7.962 / 8.185   |
| X6      | Auto              | Auto (two)    | 29.509 / 30.279 | 23.467 / 24.268 |

The X4 sample has two 1920² lenses with plastic guards. Its output here is
upscaled. The X5 sample has two 3840² lenses. Both use planar 8-bit inputs. X6
decodes to planar 10-bit, then uses the still renderer's RGB conversion. These
results do not measure native 10-bit video export or other GPUs.

For X4 automatic processing, median cold time was 122.5 ms before and 116.3 ms
after. Maximum process RSS was 505.8 and 505.9 MiB respectively. A separate
60-sample timestamp run measured median radiometry at 4.227 and 0.874 ms, stitch
at 4.057 and 2.245 ms, and packing at 0.194 and 0.199 ms. Comparing the two
optimized X4 automatic-blend rows illustrates the additional speed and quality
tradeoff of disabling readout correction. The same guard profile already selects
single-band blending.

## Exact native random-access previews

With `media`, `paired::PairedPreviewReader` is the random-access counterpart to
`PairedReader`'s continuous single-demux export path. It keeps one persistent
worker, demuxer and decoder per lens; seeks and decode proceed concurrently.
Capacity-one channels and one returned native frame per lens bound application
queues. Codec reference surfaces remain subject to the decoded-pixel bound. No
proxy pictures or intermediate video files are generated.

Opt-in `prefetch_next` overlaps one A/B decode and hardware-to-host transfer
with the caller's current-frame render using these same workers. It retains at
most one additional source pair, about 42.2 MiB for two 3840×3840 NV12 images,
excluding codec reference surfaces and native padding. Hosts should request
lookahead only during continuous playback; explicit seek and step work drains
it. Packed inputs remain serial. The possible throughput improvement depends on
decode/render resource contention and must be measured on the complete host
pipeline.

`PreviewAcceleration::Auto` selects supported FFmpeg hardware decoding and falls
back to software when device/format setup or codec decoding is unavailable;
`Software` provides a reference mode. Hardware transfer failures retry the
selected frame in software using its exact native PTS, presentation origin and
time base, then resume with its successor. Consumers own both native frame
handles and should retain them for exact current-pair exports instead of
re-seeking from rounded display time.

Playback hosts that discard source frames for cadence or clock catch-up should
use `next_selected_pair(PreviewSelection, cancel)`. All candidates are decoded
with their codec references and validated as exact A/B pairs. Only the selected
candidate needs a new host transfer; one eager prefetched candidate may already
have been copied. This preserves ordinary next-frame decode/transfer overlap
while removing transfers for additional discarded candidates. The selection
retains a current candidate while obtaining the next pair, uses the existing two
lens workers, and introduces no coordinator thread or unbounded queue. Packed
inputs stay on their existing software path.

For interactive playback, `next_selected_pair_bounded` lets the host resume
rendering after at most `max_pairs` synchronized pairs. Cadence and clock
catch-up share this limit, including the initial or prefetched candidate. When
the clock lies beyond that budget, the call returns the last decoded candidate
and the next call continues with its successor. The bound counts actual pairs
even across variable frame intervals. Decoder preroll and recovery from damaged
packets can still affect processing time.

`decode_stats()` reports validated candidates, returned CPU-readable pairs,
consumed/drained speculative pairs, and hardware transfer attempts. It excludes
codec preroll and defers prefetch accounting until replies are consumed or
drained. Compare counter deltas with acknowledged host output and stage timing;
fewer transfers do not imply fewer decoded frames or a guaranteed playback FPS.
Selection tests compare native identities and active pixel bytes with repeated
`next_pair` calls across gaps, B-frames, nonzero origins, reversed chapters and
EOF, and reject mismatched candidates even when they would be discarded.

Continuous preview seam preparation uses one lazily initialized, shared Rayon
pool capped at four workers (or the available CPU count, if smaller). Its named
workers run nested projection and correspondence tasks within that same pool.
This bounds interactive CPU competition with decode, GPU submission and other
applications without changing image sizes, solver thresholds or iteration
counts. Standalone preparation, still rendering and file export retain the
caller's normal Rayon scheduling; Fixed stitching initializes no preview pool.
Failure to create the preview pool returns a capability error. The policy is
selected per render, so returning from a continuous preview to a still does not
retain the preview CPU budget. Tests compare every correction-vector bit and
rendered byte across both scheduling policies, including AI when enabled.

Random seeks preserve an extra indexed GOP for reordered streams. Streams that
declare no B pictures use the preceding indexed keyframe directly. Non-reference
pictures with packet PTS before the target may be discarded during preroll;
reference pictures and pictures at/after the target are retained. Final camera
pairing compares rational PTS and presentation origins exactly. Generated tests
cover reordered/non-reordered media, random/backwards/repeated/EOF seeks,
chapter transitions, reversed lens order, missing partners and cancellation.

The SDK real-recording suite checks physical lens order before and after a
backward seek to catalog-selected frames. Its independent software references
hash every visible byte in the original pixel format, including both chroma
planes and both bytes of each 10-bit sample. Hashing proceeds in rawvideo plane
and row order and excludes stride padding. It also compares each visible row
from the host preview decoder after forward selection and seeking. The generated
preview suite checks transfer and materialization counters. Hardware
initialization and duplicated compressed reads depend on the adapter, source and
filesystem cache.
[Real-recording tests](testing.md#licensed-integration-corpus).
