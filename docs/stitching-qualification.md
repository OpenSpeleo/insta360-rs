# Stitching and underwater processing qualification

Qualification combines independent geometry, image, motion and inference
references with end-to-end exports through the public Rust and Python APIs. The
[recording catalog](../tests/fixtures/recordings.json) owns source identities
and expected native outputs. Compiler and dependency selections live in the
[workspace manifest](../Cargo.toml), [toolchain](../rust-toolchain.toml) and
[Python manifest](../src-python/pyproject.toml).

## Camera rendering references

FrameForge's `make diagnose-insv-stitch` compares CPU and Metal rendering with
automatic optics, preserved source color and stabilization, rolling shutter
correction and underwater restoration disabled. Each camera uses one decoded
pair shared across Off, Dynamic, Optical Flow and AI stitching modes.

The X5 and X6 references use pair 15 at a 1920 × 960 panorama size. The four
mode columns give mean absolute differences across decoded RGB8 channels. The
final columns show the largest 99th percentile and single-channel difference
across the four modes, in 0–255 units.

| Recording        |     Time |     Off | Dynamic | Optical Flow |      AI | P99 | Peak |
| ---------------- | -------: | ------: | ------: | -----------: | ------: | --: | ---: |
| X5 Dive Case Pro | 0.5005 s | 0.37763 | 0.37761 |      0.37761 | 0.37762 |   2 |   24 |
| X6 bare          | 0.5005 s | 0.01557 | 0.01560 |      0.01556 | 0.01558 |   1 |    1 |

All sixteen backend/mode combinations selected the requested backend. Repeated
renders matched their first image byte for byte, and optimized modes changed
pixels relative to Off. CPU rendering samples converted RGB while Metal can
sample native YUV planes directly. Backend differences and repeatability do not
establish visual parity with a Studio export or qualify other accessories. The
renderer and model select hardware independently. See the
[video-model reference](ai-stitching-model.md) for the separate inference
checks.

## Geometry and processing contracts

CPU and GPU consume the same validated displacement vertices. Latitude tapering
and confidence gating are included before the final mapping is checked. The
validator checks every bilinear cell, repairs unsafe local neighborhoods and
attenuates unresolved fields toward identity. Tests cover latitude boundaries,
wrapped azimuth, confidence holes, invalid vectors and preservation of safe
corrections away from a rejected region. See
[stitching optimization](stitching-optimization.md).

The Python suite exports and independently decodes Dynamic, Optical Flow and AI
images. Builds without AI assert the corresponding typed failure. Wheel and
container tests require the capabilities shipped by their package.

Native-color tests warm distinct lens histories and reject lens B after lens A
has been processed. The next valid pair must match a fresh processor on both
lenses. An uninterrupted reference proves that retained history would change the
output, so an all-identity implementation cannot satisfy the assertion.

Model qualification compares every output tensor against an independent MNN
reference. Thread-budget and GPU references run in separate processes to isolate
native session state. Resource checks verify the complete licensed payload set,
contiguous split-model reconstruction, digests and notices against the
[current inventory](sdk-provenance.md).

## X4 plastic guard overlap

The X4 plastic guard darkens the outer fisheye rim. A wide illumination blend
can admit that rim into smooth overlap. Applying the calibrated narrow seam
weights to RGB avoids the dark arc. This one-band blend is selected by the
resolved X4 calibration and lens ID 107 on both renderers. Optical projection,
correspondence and seam placement remain fixed.

The regression exports a 3200 × 1600 panorama at 0.500 seconds with
stabilization off. It measures sky patches at column 2408, row 1492 and column
776, row 1480, on opposite seams. These regions come from independently decoded
native lens images projected using the recorded V6 calibration. It averages
8-bit luma in a 5 × 9 pixel patch at each seam and in adjacent patches 20 pixels
away. The statistic is the average of the side patches minus the center.

Both patches must have center luma above 180 and absolute deviation below 2.5
levels. The test exercises CPU output on every media host and GPU output when a
compatible adapter is available. Linux and Windows CI require an adapter.

## Execution and limits

The [testing strategy](testing.md) and [CI contract](CI.md) define the core,
shipping library, CLI, isolated numerical and installed-Python suites. Run the
recording contracts in every relevant lane; compilation does not exercise them.
GPU qualification must require an adapter rather than accepting a skipped case.
Full `prek run --all-files --show-diff-on-failure` checks both hook
configurations, Rust formatting, Clippy, dependency use, Python lint and
workflow configuration.

Release qualification verifies package inventories, extracted-source behavior,
source byte identities and notices. Follow the
[release prerequisites](RELEASE.md) for publication requirements. This document
records engineering contracts and fixture observations; a local execution does
not establish hosted-platform success or publish a release.

Synthetic chart accuracy, tensor references, hashes and CPU/GPU parity do not
establish Studio pixel equivalence or underwater scene quality for every camera.
Stitched export uses software decoding, while native previews can use hardware
with software fallback. A repeated still diagnostic excludes decoding and
presentation. Performance claims require matched release-build measurements of
the complete operation; see [performance](performance.md).
