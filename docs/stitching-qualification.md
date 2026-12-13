# Stitching and underwater processing qualification

## Panoramic video comparison on December 13, 2026

FrameForge's `make diagnose-insv-stitch` rendered the original
[recordings](../tests/fixtures/recordings.json) on Apple Silicon at 1920 × 960.
The renderer used automatic optics, preserved source color and disabled
stabilization, rolling shutter correction and underwater color restoration. Each
camera used one decoded pair shared across the four modes. X4 uses frame 300 at
the exact keyframe timestamp to avoid damaged HEVC data in the preceding group.
X5 and X6 use frame 15. Frame numbers start at zero.

The four mode columns give the mean absolute difference between CPU and Metal
over all 5,529,600 decoded RGB8 channel values per panorama. The final two
columns show the largest 99th percentile and largest single difference across
the four modes, in the same 0–255 units.

| Recording        |      Time |     Off | Dynamic | Optical Flow |      AI | P99 | Peak |
| ---------------- | --------: | ------: | ------: | -----------: | ------: | --: | ---: |
| X4 guard         | 10.0100 s | 0.37393 | 0.37386 |      0.37387 | 0.37389 |   2 |   58 |
| X5 Dive Case Pro |  0.5005 s | 0.37763 | 0.37761 |      0.37761 | 0.37762 |   2 |   24 |
| X6 bare          |  0.5005 s | 0.01557 | 0.01560 |      0.01556 | 0.01558 |   1 |    1 |

All 24 combinations selected the requested rendering backend. Both repeat
renders per combination matched its first image byte for byte. Every optimized
mode changed pixels relative to Off on both backends. For both Off and AI, 768
X4 channel values and 18 X5 values differed by more than 16. X6 had none. The
peak coordinates were the same with and without AI. CPU rendering samples
converted RGB while Metal can sample 8-bit YUV planes directly. These
measurements do not isolate a single cause for the outliers. These samples
measure repeatability and backend differences. They cannot establish visual
parity with a Studio export or qualify other accessories. The renderer and model
select hardware independently. See the
[model 13001 comparison](ai-stitching-model.md) for the separate inference
checks.

## Earlier qualification

This records the September 13, 2026 qualification of the portable stitching
optimizations, X5 standard underwater housing correction, underwater color
processing and native preview changes. It supplements the reproducible commands
in [CI](CI.md), [testing](testing.md) and
[Python testing](../src-python/docs/testing.md).

## Scope and environment

Local execution used macOS ARM64 and a physical Metal adapter, Rust 1.97.1,
source-built FFmpeg 9.0 and the pinned MNN 3.6.1 CPU engine. The declared
minimum Rust version, 1.90, was checked separately without changing the primary
toolchain. Locked Linux and Windows GPU dependencies require that minimum; the
previous 1.88 declaration was inaccurate.

Native commands inherited the host application's existing SDK bootstrap and
environment and ran serially. GPU, underwater AI and AI stitching were required
through their `INSTA360_RS_REQUIRE_*` flags, so missing capabilities could not
silently turn those tests into successful skips. This is qualification of the
current MNN implementation; the separate Burn migration proposal has not been
implemented.

## Findings and regression contracts

The final seam mapping could fold even when the raw displacement field passed
its Jacobian check: latitude tapering and confidence gating changed the mapping
after validation. The correction bakes those operations into the displacement
vertices shared by CPU and WGSL, checks all corners of every bilinear cell,
repairs unsafe local neighborhoods and verifies the quantized result. A bounded
fallback attenuates an unresolved field toward identity. Tests cover latitude
boundaries, wrapped azimuth, confidence holes, invalid vectors, and preservation
of safe corrections away from a bad region. The existing Optical Flow quality
improvement threshold remains unchanged. See
[the optimization design](stitching-optimization.md).

The installed Python suite previously exposed stitching modes without executing
each optimized export. It now exports and independently decodes actual Dynamic,
Optical Flow and AI images, or checks the typed failure when AI is intentionally
absent. The strict wheel runner and clean-container smoke test require the
shipped AI stitching capability.

A new paired-color regression warms distinct lens histories and fails lens B
after lens A was already processed. The next valid pair must match a fresh
processor on both lenses. An uninterrupted reference proves the fixture can
detect retained history. This verifies the existing rollback implementation; it
did not require a production behavior change.

The September verification covered the 59 payloads present then, totaling
51,289,811 bytes. It checked digests, contiguous model reconstruction, complete
groups and notices. See the [current inventory](sdk-provenance.md) for the
revised asset set and [video model qualification](ai-stitching-model.md) for the
subsequent model 13001 numerical comparisons.

## Completed automated checks

| Check                          | Result                                                                                                                                              |
| ------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| All-feature Rust targets       | 497 passed; six opt-in tests excluded from this combined invocation                                                                                 |
| Core-only Rust targets         | 267 passed; three opt-in tests excluded                                                                                                             |
| Rust doctests                  | Two all-feature and one core-only passed                                                                                                            |
| Isolated neural references     | Both passed in separate processes                                                                                                                   |
| Exhaustive integer LUT check   | Passed across the complete 24-bit input domain in release mode                                                                                      |
| Python binding Rust tests      | Six passed both without AI features and with both AI features                                                                                       |
| Installed Python distributions | 143 tests passed on each of Python 3.10–3.14 against both the initial wheel and the wheel rebuilt from its source archive                           |
| Build and release tooling      | 92 tests passed                                                                                                                                     |
| Feature boundaries             | Core, media, GPU, CLI, underwater AI, AI stitching and media+GPU compile checks passed; disabled AI capability, renderer and export failures passed |
| Minimum compiler               | Rust 1.90 all-target, all-feature check passed                                                                                                      |
| Release artifacts              | All-feature library, CLI and examples built successfully                                                                                            |
| Cargo distributions            | All seven archives passed size, extracted-source tests, doctests, isolated neural references and locked release builds                              |
| API documentation              | All-feature documentation built with warnings denied                                                                                                |
| Opt-in performance diagnostics | Integer-neighbor and LUT diagnostics passed; AquaVision diagnostics passed separately with one, two and four MNN threads                            |

The combined-suite exclusions comprise two isolated neural references, the
exhaustive LUT check and three performance diagnostics. They are deliberately
separate from ordinary parallel tests: neural thread-budget checks require a
fresh MNN process, exhaustive enumeration runs in release mode, and timing
diagnostics do not define portable performance thresholds.

## Camera recordings

The SDK qualifies real preview, calibrated rendering, copied audio, and packet
archives against the Git LFS corpus. Each recording supplies independent packet
and native-frame expectations and its usable time intervals. The numerical
housing regressions retain source annotations and per-unit calibration as
standalone fixtures. [Recording corpus](testing.md#licensed-integration-corpus)
and [housing reference](housings.md).

## CI and release contract

Full `prek run --all-files --show-diff-on-failure` passed after reviewing the
Markdown and Python formatter edits. This included both hook configurations,
workflow lint, YAML checks, Rust formatting, all-feature workspace Clippy,
unused-dependency checks, Ruff and Bandit. Original vendor payloads remained
excluded from formatting.

At qualification time, the workflow defined Linux, macOS and Windows jobs, the
repaired-wheel tests and Linux compatibility checks for Python 3.10–3.13. It now
requires shipped AI stitching, checks the manifest-declared minimum Rust
compiler, runs the exhaustive LUT regression on Linux, and includes both
disabled-AI renderer and export failure cases.

Release verification checks the exact seven publishable crates against the
workspace, package verifier and dependency order. The Python extension remains
nonpublishable on crates.io. Release still requires the successful source CI run
and attempt for the tagged commit, builds fresh distributions and waits for all
wheel builds before either publication job. Native MNN setup, complete model
assets, license notices, package size limits and Cargo package-build
verification remain mandatory. See [release prerequisites](RELEASE.md),
including the initial publication and trusted-publisher setup for the new data
crate.

## Qualification limits

This local run does not execute the hosted platform jobs and does not publish a
release. Workflow validation is distinct from successful execution on those
runners.

Synthetic chart error, tensor references, asset hashes and CPU/GPU parity do not
establish Insta360 Studio pixel equivalence, underwater scene quality on every
camera, or temporal stability across a complete recording. The X4 comparison
below uses the original camera bytes in Git LFS.

Native preview decoding can use hardware acceleration, while stitched exports
still use software decoding and synchronous GPU output readback. MNN inference
remains CPU based. Existing performance figures predate the final seam safety
repair; they must not be presented as measurements of its latency. A repeated
still-frame diagnostic excludes decoding and presentation and is not playback
FPS. See [performance](performance.md) for the remaining pipeline boundaries.

## X4 plastic guard overlap

The LFS recording exposes a thin dark arc where the wide illumination blend
admits the darker rim of the guarded fisheye. The fixed-stitch comparison used
the same corrected V6 geometry, radiometric gains and decoded source frames on
both sides. Applying the calibrated narrow seam weights to RGB removes the arc.
This one-band blend is selected by the resolved X4 calibration and lens ID 107
on both renderers. It also avoids two low-pass source filters per overlap pixel.
Optical projection, correspondence and seam placement are unchanged by the
brightness correction.

The test uses the independently decodable keyframes at 10.010 and 12.012 seconds
with stabilization off and a 3200 × 1600 panorama. It averages 8-bit luma in a 5
× 9 pixel sky patch at each seam and in two adjacent patches 20 pixels away. The
statistic is the average of the side patches minus the center. The source lenses
also show the source of the arc. Using the recorded reversed track order, the
contributing lens has native left/center/right luma of 205.5/203.9/202.2 in the
first patch and 221.9/221.5/219.7 in the second. The opposite lens darkens at
its rim, down to 126.5 in the first patch's right flank.

| Time     | Center column, first row | Previous two-band dip | Narrow-seam dip |
| -------- | ------------------------ | --------------------- | --------------- |
| 10.010 s | 2430, 1120               | 4.2                   | 0.1             |
| 12.012 s | 766, 1120                | 4.3                   | −0.4            |

These are CPU measurements in 8-bit luma levels. The test requires the absolute
deviation below 2.5 levels in both patches and a center mean above 180. It
exercises CPU output on every media host and GPU output when a compatible
adapter is available. The Linux and Windows CI gates require an adapter. The
same recording's damaged HEVC sections cannot serve as visual references.
