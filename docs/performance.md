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

The CPU implementation evaluates projection math per output pixel. X5
radiometric correction adds two deterministic overlap prepasses sampled every
eight panorama rows, plus a 25-tap low-frequency sample only where both lenses
contribute.

The opt-in `wgpu` renderer now moves radiometric estimation, projection,
sampling, mask/seam evaluation, two-band blending, and video RGB-to-YUV420
conversion to GPU compute. It uploads decoded YUV420P and 8-bit NV12 directly;
NV12 uses R8 luma and RG8 interleaved chroma textures with decoded row strides.
This avoids full-resolution RGB conversion and scalar RGB-to-RGBA packing for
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
