# Testing strategy

See [CI](CI.md) for the automated test matrix and commands for running it
locally.

The [September stitching qualification](stitching-qualification.md) records the
current full-suite results, corrective regressions and remaining platform and
real-media limits.

CI splits Rust coverage across the core, shipping library, CLI and release
build, and numerical reference suites. A separate Python wheel suite builds and
tests the installed extension on Python 3.15 for each platform. Linux retains
compile checks for isolated features, the specific disabled-AI failure tests,
extracted-archive verification and Python 3.11–3.14 compatibility. Feature-gated
code that is absent from an all-feature build must keep focused coverage when
the matrix changes. Media fixture capabilities are checked before testing; Linux
Vulkan and Windows D3D12 execution are required, while unavailable macOS Metal
coverage is reported.

## Public fixtures

Unit and property tests use generated ISO-BMFF boxes, trailer records,
calibration strings, gyro sequences, and dual-fisheye calibration charts. They
use generated recordings and the embedded resources. Bundled-asset tests verify
the licensed payloads checked in under `data/*/assets/`, including consistent
manifests and unique paths across six data crates.

V3 container regressions build both terminal `inst` boxes and raw ExtraInfo
tails appended directly after complete media boxes. The unboxed fixture models
the framing observed in X4 media with invented metadata and payloads; it does
not contain camera footage or copied calibration. Tiny generated fixtures make
the boundary error reproducible without a licensed recording and allow precise
mutations that would be difficult to maintain in a binary sample.

The container suite checks inspection, probe/discovery, record offsets and
payloads, and presentation timestamps. Indexed, sequential, empty, and
empty-directory tails retain the same record origin in both outer layouts.
Negative cases cover impossible sizes, invalid versions and wrappers, records
overlapping the directory, footer mismatches, partial sequential prefixes, and
tail candidates inside media boxes. Read guards reject compressed-media reads,
including when `mdat` immediately precedes the tail. Component extraction checks
exact raw artifacts and directory order, and keeps damaged tails invalid while
preserving available bytes.

These tests establish framing, bounds, and API contracts. Read-only checks of
separately supplied recordings supplement them; neither synthetic fixtures nor a
single recording qualify every camera mode, optical setup, or platform.

## Licensed integration corpus

Shared, redistributable recordings live in `tests/fixtures/recordings/` as Git
LFS objects, named by camera (for example, `x4.insv`, `x5.insv`, and `x6.insv`).
See the [recordings guide](../tests/fixtures/recordings/README.md) for fetching,
adding, and documenting samples. These files are excluded from published Rust
and Python packages. CI exercises the checked-in X4 clip on each supported
platform. From the SDK root with its normal FFmpeg environment, run:

```sh
python3 scripts/ci/hydrate-lfs.py INSTA360_RS_X4_SAMPLE=tests/fixtures/recordings/insta360-x4.insv
export INSTA360_RS_X4_SAMPLE="$PWD/tests/fixtures/recordings/insta360-x4.insv"
bash scripts/ci/test-x4.sh --all-features
cargo test --locked --all-features
python -I src-python/scripts/run-tests.py
```

The dedicated Rust tests verify original packet and record payload digests,
track PTS and exact selected PNGs. The broader suites use the same path for
metadata, guard conversion, seam radiometry, signed image motion and timing.
Installed-wheel tests verify copied AAC packet contents, HEVC configuration and
sample NAL units, strict decode, and macOS AVFoundation playback. The hardware
path runs the same MP4 checks wherever the linked FFmpeg SDK and host expose a
usable hardware HEVC encoder. For the source condition and the intervals these
checks exercise, see the
[recording inventory](../tests/fixtures/recordings/README.md#insta360-x4-dual-lens-video).

Private or separately supplied large recordings remain out of tree through
`INSTA360_RS_FIXTURE_DIR`. The initial corpus contains the supplied X5 dive-case
recording. Release qualification also requires another X5 unit, air and water
profiles, 8- and 10-bit media, corrupt/truncated inputs, and a legacy paired
recording.

`INSTA360_RS_X5_SAMPLE` identifies the original
`VID_20181001_225939_00_002.insv` corpus recording. Its metadata regression has
recording-specific expected timestamps; an arbitrary X5 recording is not a
substitute. The GPU midpoint test uses that same source.

For another recording, `INSTA360_RS_PREVIEW_SAMPLE` selects the source for
native-preview comparisons. The selected-pair admission test accepts
`INSTA360_RS_PREVIEW_SAMPLE_START` in seconds. Run
`configured_real_x5_selected_preview_matches_repeated_native_decoding` to check
the August tunnel recording at 230 seconds. The separate general seek test uses
fixed timestamps through 1199 seconds and therefore needs a sufficiently long
recording. These environment-gated tests return early when their source is not
configured; an ordinary green suite alone does not establish real-media
coverage.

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
- Color correction under exact panorama rotations, cyclic gain interpolation,
  exclusion of masked pixels from low-frequency blending, GPU smoothing at
  widths smaller than its kernel, and RGB outputs with odd heights.
- Unequal positive lens exposures must not become black through correction
  extrapolation. Optical-axis brightness stays neutral on CPU and GPU. Changing
  pixels in the asymmetric lower dive-case housing must not change the panorama.
- Synchronized B-frame decoding stopped at every selection endpoint, including
  decoder flush, plus excessive timestamp divergence and smaller-gap recovery.
- Manifest validation, confined asset paths, SHA-256 vectors, compatibility
  default-deny policy, complete group loading, bundled source/stored digest
  equality, embedded resource completeness, and trained linear-SVM evaluation.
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
history, and check unchanged MNN handles, tensor allocations and Legacy LUT
storage. Media preparation also verifies that same-size frames keep temporal
history while dimension changes reuse the existing engine.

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

`ProcessingBackend::Auto` now chooses GPU first. Focused fault-injection tests
cover whole-operation CPU restart for typed GPU failures, strict explicit
backends, no retry for unrelated errors, and cleanup limited to attempt-owned
outputs. Release qualification must extend that coverage to real initialization
and mid-export failures on Metal, D3D12, and Vulkan and must run the real X5
midpoint geometry, radiometry, direction-lock, and seam corpus.

Stitched rendering uses software decoding; native random-access previews support
hardware decoding with software fallback. macOS previews query
`VTIsHardwareDecodeSupported` before creating a VideoToolbox device. Codec
mapping tests cover H.264/HEVC container aliases, runtime rejection and ProRes
tag byte order. On Macs without MPEG-4 Part 2 hardware support, native tests
assert that automatic decoding leaves the hardware context/callback unchanged
and matches software pixels and PTS. The existing failure-injection tests still
cover exact-frame software recovery after hardware transfer failure: a positive
codec capability query does not guarantee a particular stream or available
decoder resources. Asynchronous two/three-slot execution and native zero-copy
stitching surfaces are not implemented. Encoder testing must treat each
`MediaAcceleration` policy and codec independently: `Hardware` and `Software`
are strict, while `Auto` retries eligible candidates on configuration/opening
failure. Mid-stream encoder restart coverage remains open. Performance
qualification requires matched release-build warm-run medians; current
functional tests make no speed claim.

HEVC color regressions check that RGB black/white convert to limited-range luma
(16/235) with neutral chroma, both with and without Rec.709 conversion. The MP4
writer test checks explicit encoder range and reopens completed output to verify
range, primaries and transfer metadata; unconverted output must not be tagged as
Rec.709.

Bundled-asset tests load every embedded payload through the verified provider,
check whole-file digests, contiguous original model parts and their reassembled
source digest, the complete CoreML and underwater groups, and parse every
bundled SVM. The new video group includes model 213 and seven original CoreML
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

Real-output iteration uses a cheap still gate before each video encode. For the
supplied X5 sample, the centered acceptance clip is 15 seconds at 1920×960. Its
midpoint is inspected for full coverage, dome/rim leakage, duplicated features,
seam-gradient spikes, horizon behavior, and local luma/chroma jumps.

## Bundled color transform

The color consumer has independent trilinear references and actual original-LUT
values, bounds/malformed-input cases, and all three bundled CUBE parse checks.
Recording-marker tests distinguish I-Log from legacy log and reject conflicting
or malformed capture declarations. Media session tests prove image and video
paths apply the selected asset. GPU tests compare the converted panorama with
CPU LUT evaluation within one code value; a primary-color test checks the CPU
BT.709 encoder matrix/range. See [asset usage](asset-usage.md) for the generated
INSV/FFmpeg comparison results.

## Housing, layout and underwater contracts

The shared model decoder has direct `mnn::tests` coverage for all three audited
models (197, 198 and 213). Tests reassemble the split model, compare decrypted
bytes with recorded SHA-256 identities, check both encrypted edges, and preserve
the plaintext body and original resources. Unknown or mismatched identities,
truncation, extra bytes, wrapper corruption and corruption on either side of the
encryption boundaries must return typed errors before native model parsing.
These tests use bundled assets without initializing an MNN inference session.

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

Synthetic fixtures exercise camera-scoped V1/V2/V3/V6 profiles, dual-track,
legacy two-file and explicitly marked packed panoramas, rational timestamp
pairing, chapter boundaries, audio packet identity and bounded queue stress.
Calibration tests cover metadata state versus encoded ID, independent overrides,
strict conflicts, Pro 119/120 versus standard 117/118, per-unit parameter
preservation and sensor-crop normalization without double application. CPU/GPU
tests use identical prepared masks, invalid-tap exclusion and independent
angular ownership expectations.

Scalar Legacy tests cover channel gains, sampled histograms, reflected guided
filter windows, native morphology, fixed-point resize, ILUT tetrahedral
interpolation and temporal resets. AI tests execute both original models through
the independently built pinned MNN engine, all four styles, repeated analysis
updates and reset reproducibility. These establish specific formulas, resource
integrity and executable graph contracts; they do not establish Studio pixel
identity, underwater scene quality, or camera/platform release qualification.

`INSTA360_RS_REQUIRE_GPU=1` makes a missing GPU fail in Rust and Python.
`INSTA360_RS_REQUIRE_UNDERWATER_AI=1` makes the strict Python runner fail if its
installed extension lacks the AI engine. CI executes the full installed-wheel
suite on Python 3.11–3.15, including actual restoration exports.

The historical `x5_iteration6_acceptance.json` records the earlier mistaken
Pro-to-117 mapping. It is explicitly superseded and is not asserted as current
quality evidence. Corrected real-output qualification must use lens 119 and the
current source-coordinate/mask pipeline.

A local X5 Pro midpoint smoke check exports the supplied recording at 1920×960
with stabilization Off and housing/environment Auto on CPU and Metal. Both
reports select source 113 → target 119 and apply sensor-crop normalization. This
check verifies an actual recording passes the pipeline; its visual inspection
and CPU/GPU pixel comparison do not establish vendor quality parity. The
generated-camera tests and recorded optical reports remain the reproducible
regression contracts.

## Historical housing implementation verification

Local verification on macOS ARM64 with Metal, Rust 1.97.1, FFmpeg 8.1.2 and the
pinned MNN CPU build covered the following configurations. Counts represent test
targets in the housing implementation snapshot, not a proof that every possible
recording or device is supported.

| Rust configuration | Passing tests across all targets | Passing doctests | Release library, binaries and examples |
| ------------------ | -------------------------------: | ---------------: | -------------------------------------- |
| Default            |                              226 |                1 | Passed                                 |
| Media              |                              350 |                2 | Passed                                 |
| GPU                |                              249 |                1 | Passed                                 |
| CLI                |                              358 |                2 | Passed                                 |
| Underwater AI      |                              235 |                1 | Passed                                 |
| All features       |                              393 |                2 | Passed                                 |

The Python binding's five Rust tests and all 54 build-script tests passed. Each
of Python 3.10–3.14 ran the complete 141-test installed-native suite against
both the initial wheel and the wheel rebuilt from its source archive, with GPU
and underwater AI required. All six crate archives passed their size limits,
extracted-source tests, doctests and release builds. Original asset bytes,
reassembled model identities and packaged MNN notices were checked.

The supplied `VID_20181001_225939_00_002.insv` also passed bounded probe, paired
decoding, stabilization preparation, PNG export, a one-second HEVC export and
copied-audio checks. Native preview seeks also matched the software reader at
five timestamps, including backward seeks. Separate 1920×960 midpoint CPU/Metal
exports selected Pro lens 119 and applied the sensor window. These local checks
do not establish Studio pixel equivalence or qualification on other cameras,
operating systems or GPUs. CI's cross-platform all-feature jobs remain necessary
platform checks; macOS GPU execution still depends on an available Metal
adapter.
