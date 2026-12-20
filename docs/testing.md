# Testing strategy

See [CI](CI.md) for the automated test matrix and commands for running it
locally.

The [stitching qualification](stitching-qualification.md) defines geometry,
image and inference contracts and real-media limits. The
[video reference](../tests/reference/README.md#video-stitching) covers the seam
model.

CI splits Rust coverage across the core, shipping library, CLI and release
build, and numerical reference suites. A separate Python wheel suite builds and
tests both repaired wheels on standard CPython 3.15 and the dual-ABI wheel on
free-threaded 3.15t for each platform. Linux retains compile checks for isolated
features, the specific disabled-AI failure tests, extracted-archive verification
and a compatibility matrix covering standard 3.11–3.15 and free-threaded 3.15t.
Feature-gated code that is absent from an all-feature build must keep focused
coverage when the matrix changes. Media fixture capabilities are checked before
testing; Linux Vulkan and Windows D3D12 execution are required, while
unavailable macOS Metal coverage is reported.

## Public fixtures

Unit and property tests use generated ISO-BMFF boxes, trailer records,
calibration strings, gyro sequences, and dual-fisheye calibration charts. They
use generated recordings and the embedded resources. Bundled-asset tests verify
the licensed payloads checked in under `data/*/assets/`, including consistent
manifests and unique paths across six data crates.

`tests/config.rs` checks that partial `OpticalConfig` values leave omitted
components automatic, preserve explicit absence and reject unknown fields. The
recording tests reuse the effective optics to correct a malformed accessory
declaration. The Python job tests verify that replacing `config.optics` leaves
an export already in progress unchanged.

V3 container regressions build both terminal `inst` boxes and raw ExtraInfo
tails appended directly after complete media boxes. The unboxed fixture models
the framing observed in X4 media with invented metadata and payloads; it does
not contain camera footage or copied calibration. Tiny generated fixtures make
the boundary error reproducible without a camera recording and allow precise
mutations that would be difficult to maintain in a binary sample.

The container suite checks inspection, probe/discovery, record offsets and
payloads, and presentation timestamps. Indexed, sequential, empty, and
empty-directory tails retain the same record origin in both outer layouts.
Negative cases cover impossible sizes, invalid versions and wrappers, records
overlapping the directory, footer mismatches, partial sequential prefixes, and
tail candidates inside media boxes. Real sparse files exercise large `mdat`
payloads immediately before the trailer or timing tables. Linux also measures
bytes read by the test thread and enforces an 8 KiB budget for these scans.
Component extraction checks exact raw artifacts and directory order, and keeps
damaged tails invalid while preserving available bytes.

These tests establish framing, bounds, and API contracts. Read-only checks of
separately supplied recordings supplement them; neither synthetic fixtures nor a
single recording qualify every camera mode, optical setup, or platform.

## Camera recording corpus

The four named recordings live in Git LFS. The SDK suite verifies the bytes
against the committed pointers before testing. Core reads the original headers
and every indexed record. Shipping tests exercise public stream access, lens
pairing and the unpacked archive. CPU previews for both lenses are compared
byte-for-byte to FFmpeg using the catalogued planar layout, matrix and sample
range. CLI tests use ffprobe to check copied AAC packet hashes and presentation
times after MP4 edit lists are applied. They read sample durations with edit
lists disabled so the initial audio delay cannot affect the reported length of
the final packet on FFmpeg 6. The Python suite inspects both lenses, checks
every original packet against the file, and stitches and reopens short HEVC
movies with copied AAC. On macOS it also decodes the exported frames through
AVFoundation. Each camera has required tests in each lane. Optional hardware
encoding needs a usable device.

`lfs_x4_air_vertical_seam_alignment` checks zero-based frames 36 and 195 of the
X4 Air recording. It projects the two decoded luma planes separately at 1920 ×
960 before blending or stabilization. At each seam (columns 480 and 1440) it
matches an 18 × 232 patch by zero-mean normalized correlation over ±7 horizontal
and ±14 vertical pixels. Allowing horizontal displacement accounts for scene
parallax. Each match must score at least 0.85 with at most one pixel of vertical
displacement. The previous rotation order produced −8 and +8 pixels on both
frames. These limits apply to the selected patches and resolution. The
[worker comparison](studio-projection.md#independent-comparison-with-studio-606)
checks the underlying mounts separately for all four layouts.

From the SDK root with the normal FFmpeg environment:

```sh
python3 scripts/ci/hydrate-lfs.py
export INSTA360_RS_RECORDINGS_DIR="$PWD/tests/fixtures/recordings"
python3 scripts/ci/test-recordings.py core
SDK_LIBRARY_FEATURES=media,gpu,underwater-ai,ai-stitching python3 scripts/ci/test-recordings.py shipping
python3 scripts/ci/test-recordings.py cli
python -I -X faulthandler src-python/scripts/run-tests.py --require-recordings
```

The [recording inventory](../tests/fixtures/recordings/README.md) describes the
X4 guard and sensor readout, X4 Air bare lenses and separate exposure clocks, X5
Pro optics and fourth timecode track, and X6 Main10 video and padded trailer.
Package builds exclude all four camera payloads.

The [corpus catalog](../tests/fixtures/recordings.json) separates physical
`layouts` from media expectations in `recordings`. A layout orders temporal
chapters, then simultaneous inputs within each chapter. Core tests open the
originals in reverse selection order, check split and group declarations, verify
capture clock eligibility and compare the resolved order. Discoverable layouts
must also resolve from each individual original. FrameForge checks that the
selected parts survive import and restore. The four current layouts each have
one original. No multi-file camera capture has been qualified here.

Rust, the Python bindings and FrameForge share the full media expectations for
each qualified original. The optional override for one file has the form
`INSTA360_RS_<ID>_SAMPLE`, including `INSTA360_RS_X5_SAMPLE`. Use
`INSTA360_RS_RECORDINGS_DIR` for the whole corpus and for multi-file layouts. CI
verifies every catalog filename and byte stream against the committed LFS
pointers before exposing the directory to consumers.

## Required checks

- Rust formatting, Clippy, unit tests, documentation tests, and release builds
  using the compiler selected by `rust-toolchain.toml`.
- Parser fuzz targets and bounded-allocation regression cases.
- Component extraction: V2/JSON and V3 indexed/sequential tails, unused zero
  directory slots, opaque/repeated records, corrupt framing, and original raw
  bytes. Compare original packet boundaries and bytes with raw artifacts and
  video/audio container copies; cover subtitles, attachments, side data, and
  unsupported muxer fallback.
- Direct stream readers: independent packet/decoder cursors, B-frame draining,
  seeking after EOF, backward seeks, per-track timing, and absence of
  intermediate files. The `read_stream` example reads real lens frames in
  memory.
- Extraction destination ownership: reject nonempty/symlink targets, publish
  only complete output, and remove partial first-input artifacts if a companion
  fails. Python extraction and stream tests run against the built extension with
  `python -m unittest discover -s src-python/tests`.
- Exact stitch-metadata tag/wire parsing, bounded unknown-field retention, and
  invalid crop/field-number cases, including tag-64 exposure-file alignment
  against actual PTS, signed pre-roll, nearest-frame anchoring, and clock drift.
- Camera alias/lens/profile registry completeness, shared-ID ambiguity, exact
  FOV/blend provenance, and recorded-blend precedence.
- Analytical gravity/gyro trajectories around every axis, irregular sample
  intervals, upside-down starts, rejected acceleration, optional stationary
  bias, angular winding, saturation, telemetry gaps, and strict coverage.
- X5 mounting against twelve independent optical camera rotations, covering both
  signs of all three axes. Consecutive real-video frames must confirm reduced
  scene rotation; a plausible upright still does not validate mounting.
- Forward-generated rolling-shutter scenes with known world rays; corrected
  error must improve over disabled correction. Check scan direction/crop,
  per-lens timing, zero-motion equivalence, and actual CPU/GPU parity.
- CPU/GPU geometric equivalence within interpolation tolerance.
- Compare visibility bounds with independently rotated rays at intermediate
  sensor times. Check the original sample grid, wide rotations, non-opposing
  lenses and capture-time FOV crossings.
- Compare automatic and explicit seam blends with synthetic guarded and bare
  lenses, masked chroma neighbors and unequal exposures. Switch blends on the
  same renderer. Verify preview and still export on each decoded layout.
- Repeat the [GPU benchmark](performance.md#measuring-stitch-performance) at
  identical settings. Check frame hashes before comparing timings. Treat
  unavailable timestamps separately from a skipped pass.
- Color correction under exact panorama rotations, cyclic gain interpolation,
  exclusion of masked pixels from low-frequency blending, GPU smoothing at
  widths smaller than its kernel, and RGB outputs with odd heights.
- Unequal positive lens exposures must not become black through correction
  extrapolation. Optical-axis brightness stays neutral on CPU and GPU. Changing
  pixels in the asymmetric lower dive-case housing must not change the panorama.
- Synchronized B-frame decoding stopped at every selection endpoint, including
  decoder flush, plus excessive timestamp divergence and smaller-gap recovery.
- Manifest validation, confined asset paths, SHA-256 vectors, compatibility
  qualification-independent resource selection, complete group loading, bundled
  source/stored digest equality, embedded resource completeness, and trained
  linear-SVM evaluation.
- X5 V6 physical-profile conversion, lens-type/FOV selection, spherical alpha,
  finite 180-degree hard seams, source-mask radius interpolation, and
  deterministic color-adjustment ramps.
- Clean Python wheel installation and file-conversion smoke tests.
- Cancellation, backpressure, atomic output, and complete-file soak tests.
- Sequence video export: split/unsplit decoded pixel equality, a single encoder
  and renderer across boundaries, recording-wide clipping, copied audio packet
  identity and sub-millisecond A/V offsets in full and clipped exports,
  continued gravity pose/unwrapped heading, and strict rejection of conflicting
  telemetry or reset camera clocks. See
  [sequence stitching](sequence-stitching.md).

Restoration resize tests compare A→B→A first-frame output with independently
prepared sessions, verify invalid dimensions preserve the usable session and
history, and check unchanged MNN handles and tensor allocations. Media
preparation also verifies that same-size frames keep temporal history while
dimension changes reuse the existing engine.

The continuous native-color failure regression warms two distinct lens
histories, rejects an unsupported HDR transfer on lens B after lens A has been
processed, and compares the next valid pair against a fresh processor. A
separate uninterrupted reference confirms that both retained histories would
otherwise affect the output. This verifies partial-pair rollback as well as
successful-frame temporal reuse.

## GPU qualification status

Windows discovery and rendering share an explicit DXC compiler policy. The
Windows x64 MSVC build links DXC through `wgpu/static-dxc`, so applications and
Python wheels do not need an external compiler DLL. Other Windows targets
require a compatible `dxcompiler.dll`; they must not fall back to FXC, which
silently miscompiles the complete stitch shader into black or saturated output.
Shader debug information, API validation, and error scopes remain enabled under
their normal settings. Cargo profiles, projection math, and frame resource reuse
are unaffected. The static compiler adds build/download and binary-size costs on
Windows x64, without adding per-frame work.

The original LUT-cache and three restoration baseline regressions reproduce the
FXC failure and pass with DXC on Microsoft's software D3D12 adapter. Run the
full Windows GPU suite with `INSTA360_RS_REQUIRE_GPU=1` and without an external
DXC installation to qualify the embedded compiler as well as initialization,
allocation validation, RGB/YUV sampling, motion, restoration, and reuse.

Restoration bridge and LUT-cache tests first qualify the uncorrected panorama
against independently known solid RGB colors. Direct GPU NV12 fixtures use
BT.709 limited-range reference values. Mixed NV12/YUV420P restoration fixtures
instead compare GPU stitching with a CPU panorama after the shared FFmpeg RGB
conversion, while independently requiring the CPU fixture's positive, increasing
R/G/B channels and absence of saturation. This prevents two all-black renders
from satisfying parity. FFmpeg's integer conversion can differ by several byte
levels from the ideal BT.709 result depending on pixel format and CPU
implementation; do not apply the direct GPU conversion's tolerance to that
boundary. The GPU/CPU comparison retains a two-level per-channel tolerance, and
the restoration effect and image/video comparisons remain separate checks.
Assertion messages identify the first incorrect pixel and the selected backend
or adapter where relevant, rather than dumping entire image buffers.

Prepared-correction parity compares each backend's signed RGB change from its
own fixed-calibration render, at both tested output sizes and with global
rotation. The mean difference between these effects must stay below 0.2 byte
levels and the maximum at most 8. Total error must also stay below half the CPU
correction magnitude, so an ignored or zero correction cannot pass on a weak
signal. Baseline projection and texture-filtering differences are covered by the
separate absolute-render and independent world-ray tests; they must not be
attributed to the prepared correction. In particular, Mesa software Vulkan can
exceed the correction budget even with no plan applied.

Current focused tests cover adapter discovery, synthetic RGB CPU/GPU parity,
same-adapter repeatability, neutral planar YUV420P upload, and encoder-layout
YUV420P output. NV12 tests compare against the planar GPU path with padded and
odd-sized planes, color matrices/ranges, chroma placement, LUTs and sensor
motion; malformed UV strides and truncated planes are rejected. A media test
asserts that NV12 retains the source identity and never initializes an RGB
converter. GPU unit tests compare packed RGB24 readback against independently
stripped synthetic RGBA bytes, including every partial-block length, arbitrary
alpha, multiple dispatch rows and repeated writes to reused buffers. The frame
cache test verifies output and readback buffer reuse as well as pixel stability.
RGB upload tests read the actual RGBA8 storage texture and compare every byte,
including all channel values, odd tails and repeated one/two-row strips. This
exercises queued buffer/uniform reuse before earlier dispatches finish. A P010
media reference verifies that high-bit-depth frames still use the established
RGB conversion before GPU upload and keep their original samples and PTS. A
successful test on one Metal adapter proves only that the portable vertical
slice can execute there; it does not establish cross-platform real-X5
qualification or an end-to-end speedup.

`ProcessingBackend::Auto` tries the GPU first. A two-lens MJPEG recording
exceeds the requested device texture width while keeping the frame buffers
small. On a GPU build with an adapter, explicit GPU rendering reports the
texture limit. Auto renders the same pixels as explicit CPU, exports both PNG
frames and a playable HEVC movie, and removes partial images when a CPU restart
is canceled. Media-only builds exercise the same operations with the GPU feature
absent. The recording suite also compares explicit GPU output with CPU output on
the cataloged camera originals.

Stitched rendering uses software decoding; native random-access previews support
hardware decoding with software fallback. macOS previews query
`VTIsHardwareDecodeSupported` before creating a VideoToolbox device. Codec
mapping tests cover H.264/HEVC container aliases, runtime rejection and ProRes
tag byte order. On Macs without MPEG-4 Part 2 hardware support, native tests
assert that automatic decoding leaves the hardware context/callback unchanged
and matches software pixels and PTS. Recovery reopens a real B-frame stream at a
retained native timestamp after EOF and compares both the recovered frame and
its successor against independent sequential decoding. An absent timestamp and a
cancelled recovery must fail. Real camera recordings check that bounded prefetch
and forward selection deliver the pixels from an independent seek. Asynchronous
two/three-slot execution and native zero-copy stitching surfaces are not
implemented. Encoder testing must treat each `MediaAcceleration` policy and
codec independently: `Hardware` and `Software` are strict, while `Auto` retries
eligible candidates on configuration/opening failure. Mid-stream encoder restart
coverage remains open. Performance qualification requires matched release-build
warm-run medians; current functional tests make no speed claim.

HEVC color regressions check that RGB black/white convert to limited-range luma
(16/235) with neutral chroma, both with and without Rec.709 conversion. The MP4
writer test checks explicit encoder range and reopens completed output to verify
range, primaries and transfer metadata; unconverted output must not be tagged as
Rec.709.

Bundled-asset tests load every embedded payload through the verified provider,
check whole-file digests, contiguous original model parts and their reassembled
source digest, the complete CoreML and underwater groups, and parse every
bundled SVM. The video group includes model 13001 and five original CoreML
files. Provider tests cover invalid paths and missing resources. These checks
use embedded resources and do not execute vendor code. Model possession is not
an inference qualification: accessory preprocessing, AI seam tensors, and
restoration stages require their own labeled/golden corpus.
[Video AI model tests](ai-stitching-model.md#verification) compare every output
tensor value against a standalone MNN reference and verify cylindrical geometry,
accepted corrections and CPU/GPU rendered parity.

Atomic-output tests treat `.insta360-rs-part` as an internal incomplete file,
not a playable preview. Video success requires encoder flush, MP4 trailer write,
muxer close, and final rename; cancellation, GPU retry, and failure must remove
the attempt-owned temporary artifact.

## Bundled color transform

The color consumer has independent trilinear references and actual original-LUT
values, bounds/malformed-input cases, and all four bundled CUBE parse checks.
Recording-marker tests distinguish I-Log from plain log and reject conflicting
or malformed capture declarations. Media session tests prove image and video
paths apply the selected asset. GPU tests compare the converted panorama with
CPU LUT evaluation within one code value; a primary-color test checks the CPU
BT.709 encoder matrix/range. See [asset usage](asset-usage.md) for the generated
INSV/FFmpeg comparison results.

## Housing, layout and underwater contracts

The shared model decoder has direct `mnn::tests` coverage for the five inference
models (54, 197, 198, 207 and 13001). Tests reassemble the split model and
compare decoded bytes with independently measured SHA-256 identities. They check
the V1 underwater models’ clear middle region and encrypted edges, plus the V2
video model’s encoded body, edge boundaries and nine-byte footer. Unknown or
mismatched identities, truncation, extra bytes, wrapper corruption and
corruption on either side of the encryption boundaries must return typed errors
before native model parsing. These tests use bundled assets without initializing
an MNN inference session.

The module is compiled only with `underwater-ai` or `ai-stitching`; a default
feature test run cannot verify its AES dependency compatibility. The existing
all-feature SDK CI suite and FrameForge's `all-insv` checks include these tests.
FrameForge's `make test-rust` compiles this dependency but does not run its unit
tests, because the SDK is a separate workspace. From the FrameForge root, run
the focused suite with
`make test-insv-stitch INSV_TEST_ARGS='--lib mnn::tests'`. The standard native
SDK setup and link prerequisites still apply. After changing optional
dependencies, verify their enabled feature builds: formatting or default-feature
tests alone cannot establish that the changed dependency API compiles.

Hydrated recording tests exercise both metadata and
[image-derived optics](housings.md#image-based-resolution), adjacent-frame
enhancement and still resets. The native precision test uses encoder reports and
the actual decoded HEVC to check 10-bit retention where supported. These
contracts use the same catalog as the FrameForge application. Synthetic fixtures
exercise camera-scoped V1/V2/V3/V6 profiles, dual-track, two-file and explicitly
marked packed panoramas, rational timestamp pairing, chapter boundaries, audio
packet identity and bounded queue stress. Calibration tests cover metadata state
versus encoded ID, independent overrides, strict conflicts, Pro 119/120 versus
standard 117/118, per-unit parameter preservation and sensor-crop normalization
without double application. CPU/GPU tests use identical prepared masks,
invalid-tap exclusion and independent angular ownership expectations.

AI tests execute both original models through the independently built pinned MNN
engine, all four styles, repeated analysis updates and reset reproducibility.
These establish specific formulas, resource integrity and executable graph
contracts; they do not establish Studio pixel identity, underwater scene
quality, or camera/platform release qualification.

`INSTA360_RS_REQUIRE_GPU=1` makes a missing GPU fail in Rust and Python.
`INSTA360_RS_REQUIRE_UNDERWATER_AI=1` makes the strict Python runner fail if its
installed extension lacks the AI engine. CI executes the full installed-wheel
suite on standard CPython 3.11–3.15 and free-threaded 3.15t, including actual
restoration exports.

## Housing verification

Run the core, shipping-feature and CLI suites for housing changes. Verify the
installed Python extension separately, including required GPU and underwater AI
capabilities for the distribution being qualified. The commands and feature
boundaries are defined in [CI](CI.md), and the public binding contracts are in
[Python testing](../src-python/docs/testing.md).

Independent radial-profile references, original calibration parameters and
sensor-crop normalization check physical geometry. CPU and GPU fixtures check
identical masks, source ownership, invalid taps and housing exclusion. Real
recordings exercise metadata and image-derived optics, native lens identity,
stitching, restoration and copied audio through the public APIs. Packaging
checks verify licensed source bytes, model reconstruction, complete asset groups
and notices in extracted distributions.
