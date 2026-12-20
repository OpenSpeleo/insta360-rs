# Build, FFI, and API tests

The installed extension exercises generated recordings and the four shared
camera recordings. Each real-camera case reads every original stream, compares
packet bytes and timing, seeks both lenses and exports a five-frame HEVC/AAC
movie. The suite checks codec configuration, copied audio and strict decoding.
macOS also decodes all five frames through AVFoundation. Use
`python scripts/run-tests.py --require-recordings` from `src-python` with the
extension installed to make a missing or skipped recording fail the run.
Hardware encoding runs when the linked SDK and host expose a usable encoder.
[Fixture setup and qualification commands](../../docs/testing.md#camera-recording-corpus).

The 384×192 direction-locked PNG comparison requires explicit CPU and GPU
exports without fallback. Mean absolute RGB channel error must stay at or below
one byte level. The 99th percentile limit is three levels for both RGB and
BT.709 luma. For 8-bit planar 4:2:0 on software Vulkan only, the RGB limit is
four. The GPU filters YUV before conversion while the CPU filters converted RGB.
On Mesa 25.2.8 llvmpipe, the X4 Air frame at index 15 measured 0.836 mean RGB
error, 4 at the RGB 99th percentile and 1.93 at the luma 99th percentile. The
luma limit stays the same across adapters.

## Run the tests from a checkout

From `src-python`, run `uv run pytest`. To run a single recording's cases, use
`uv run pytest tests/test_recordings.py -k TestRecording_x5`. Pytest and the
installed-wheel runner discover the same tests from the shared recording
catalog. A checkout with hydrated Git LFS files exercises those recordings
automatically. Missing files and LFS pointers appear as skips in ordinary local
runs. An explicit recording path is required to contain the original.

Use `uv run pytest -rs` to see why individual tests skipped. The hardware HEVC
cases check the encoders in the SDK linked to the extension. A separate `ffmpeg`
executable can expose a different set of encoders.

On Apple Silicon, MNN prints CPU capabilities and tests an optional Metal tensor
kernel when it creates a Metal backend. Its native stdout can flush after pytest
prints the summary. On an M5 Pro with a Python executable linked against the
macOS 15 SDK, the default Metal shading language was 3.2. The tensor probe
failed to compile, and MNN used its other Metal kernels. The same probe compiled
and created a pipeline when explicitly given Metal 4.0.

## Complete build verification

The distribution check verifies the
[wheel tags](installation.md#wheel-compatibility) and package metadata for the
selected interpreters. Use the [native build prerequisites](installation.md) and
configured FFmpeg libraries. Run from the repository root:

```sh
python src-python/scripts/test.py
```

The runner requires Cargo, uv, `ffmpeg` and `ffprobe`. It copies the workspace
into a temporary directory and stages project and MNN notices at the same
distinct paths used by release builders. It checks the source archive for docs,
tests, build scripts, Rust sources and byte-identical embedded assets.

For each requested ABI, the runner builds a wheel directly from the staged
checkout and another from the extracted archive. It checks the filename against
the embedded tags, package metadata, native module, license files, MNN notices,
type stubs and `py.typed`. Each wheel and interpreter combination gets a fresh
environment. The rebuilt wheels run the tests shipped in the archive. All suites
run outside the checkout in Python isolated mode (`-I`).

uv uses the project lock to constrain the isolated builds. Cargo reuses
`target/python-tests` or the configured `CARGO_TARGET_DIR`.

Repeat `--python` to exercise multiple CPython versions in one run.

```sh
python src-python/scripts/test.py --python 3.11 --python 3.15 --python 3.15t
```

Use the minor selectors `3.11`, `3.12`, `3.13`, `3.14`, `3.15` and `3.15t`. The
default is the calling interpreter's minor and threading mode. The runner
explicitly selects GIL-enabled builds for 3.14 and 3.15. Standard 3.15 exercises
both wheels independently. The `3.15t` selector tests only the dual-ABI wheel on
free-threaded CPython.

## Fast iteration against an installed extension

```sh
uv sync --project src-python --locked --reinstall-package insta360-rs
uv run --project src-python python -I -X faulthandler src-python/scripts/run-tests.py
uv run --project src-python pytest src-python/tests/test_stream.py
ruff check src-python/python src-python/tests src-python/scripts
ruff format --check src-python/python src-python/tests src-python/scripts
cargo fmt --manifest-path src-python/Cargo.toml -- --check
cargo clippy --manifest-path src-python/Cargo.toml --all-targets -- -D warnings
cargo test -p insta360-rs --all-features
```

`unittest` does not compile Rust. Rebuild after changing native code, then start
a new interpreter. The packaging runner prevents accidental use of an old
extension or a wrapper imported directly from the source tree.

## Pre-commit hooks and CI

[`src-python/.pre-commit-config.yaml`](../.pre-commit-config.yaml) adapts the
general file checks, Ruff lint/format, Markdown formatting, and Bandit checks
from
[SpeleoDB's configuration](https://github.com/OpenSpeleo/SpeleoDB/blob/master/.pre-commit-config.yaml).
Ruff uses this package's `pyproject.toml` and Python 3.11 language target;
isolated hook tools use Python 3.15. Bandit scans the shipped wrapper and build
helpers. Python tests run separately from pre-commit, through the manual
commands above or the dedicated CI jobs.

Run the Python hooks without building or installing the extension:

```sh
prek -C src-python run --all-files
```

Root `prek run --all-files` also discovers this nested configuration. Hooks
execute relative to `src-python`, so the same command works from either project
directory. If prek cached discovery before this file existed, add `--refresh`.
Ruff and formatting hooks can rewrite files; review changes and rerun them.

`scripts/run-tests.py` requires an installed compiled extension, `ffmpeg` and
`ffprobe` on PATH, software HEVC support in the linked libraries, and a nonempty
test suite. Missing prerequisites fail instead of turning media coverage into
skips. Rebuild the extension after Rust changes before running tests.

CI's Full prek job runs both hook configurations. Linux x86_64, macOS ARM64 and
Windows x86_64 each run `scripts/run-tests.py --require-recordings` on standard
3.15 with each repaired wheel, then on 3.15t with the `cp315-abi3.abi3t` wheel.
macOS also tests the editable installation on 3.15t.

The Linux compatibility matrix downloads `python-test-dist-linux-x86_64` and
tests `cp311-abi3` on standard 3.11–3.15 and `cp315-abi3.abi3t` on 3.15t.
[CI](../../docs/CI.md) also checks both wheels in clean Linux containers. After
a matching version tag passes CI, `release.yml` builds and repairs fresh
distributions without rerunning the suites or publishing CI's test wheels.

## Contract coverage

| Tests                   | What they verify                                                                                                                                                                                                                                             |
| ----------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `test_public_api.py`    | Real extension import, installed version, exports, exception hierarchy, installed stubs/member/signature parity, every wrapper's arguments/defaults/return/error propagation.                                                                                |
| `test_config.py`        | All enum members, constructor/preset defaults, property mutation, dimensions and native type/range validation, capabilities and adapter fields.                                                                                                              |
| `test_probe.py`         | INSV framing/metadata, camera aliases, optional values, timing, trailer/track/calibration/motion fields, path discovery, defensive result copies and typed errors.                                                                                           |
| `test_extract.py`       | V2/V3 tails, records/streams/audio, decoded metadata and manifest, original bytes and packet hashes, paired inputs, destination safety and rollback.                                                                                                         |
| `test_stream.py`        | Descriptors, independent readers, packet payload/flags/side data against FFprobe, RGB colors, PTS/time bases, B-frame draining and seeks, EOF recovery, lifetime and concurrent access.                                                                      |
| `test_exports.py`       | Selection/interval validation, native errors, calibrated CPU PNG/JPEG/HEVC output, Dynamic/Optical Flow/AI seam exports and unavailable-AI errors, sorting/deduplication, scaling/quality/color/stabilization, underwater preset, atomic output and cleanup. |
| `test_jobs.py`          | Async frame/video success, progress/backend/warnings, result consumption, cancellation, simultaneous waiters, GIL release, configuration snapshots and GPU-unavailable fallback.                                                                             |
| `test_stabilization.py` | Camera-clock/exposure alignment, stabilization across seeks, rolling-shutter policies, and malformed motion metadata.                                                                                                                                        |

FFmpeg creates short two-track recordings with distinguishable colors/patterns,
AAC audio, and B-frames. Helpers append generated INSV metadata and calibration.
FFprobe independently checks stream/packet properties; image and video output is
decoded and inspected. Byte comparisons verify preservation and frame selection
without depending on encoder output being identical across FFmpeg releases. The
seam blend test renders one frame with each policy. For this fixture, automatic
and two-band output must have identical RGB pixels, and single-band output must
differ.

Path assertions require absolute paths and use `Path.samefile()` to check file
or directory identity, including Unicode filenames. Rust's canonical Windows
paths can retain the `\\?\` prefix and expand short names, so their spelling
need not match Python's `Path.resolve()` output. Keep the native paths intact so
extended Windows paths remain usable.

Read extraction manifests, decoded JSON metadata, and JSONL packet indexes with
`encoding="utf-8"`. The Windows default encoding can turn UTF-8 into valid JSON
with corrupted source paths, causing `samefile()` to fail on an existing file.
Apply the same rule to typing stubs, asset manifests and package TOML, including
staging rewrites. CI helpers also preserve UTF-8 when relocating SDK paths,
writing GitHub environment files, and decoding GitHub API JSON. ASCII-only
fixtures cannot establish that these boundaries preserve non-ASCII text.

Video success coverage needs a software HEVC encoder in the linked FFmpeg.
Audio-copy tests exercise both synchronous and asynchronous exports with default
and explicit `COPY`, compare compressed packet hashes and rational PTS/DTS with
FFprobe, and repeat clipped exports with sub-millisecond A/V offsets. They also
compare stored sample durations with MP4 edit lists disabled, verifying packet
hashes align with the normal playback view used for timestamp checks. This
avoids FFprobe 6.1's last-packet duration calculation subtracting the initial
audio delay from the packet duration; it does not relax the duration or A/V
offset checks. They cover ALAC, silent-source warnings, and unsupported AC3
rejection with `DROP` as an explicit fallback. Fixture generation therefore also
needs FFmpeg's native ALAC and AC3 encoders. Capability-dependent tests report
unavailable hardware explicitly. A full validation run must include software
HEVC success tests; a run with skips does not prove video export.
GPU-unavailable/fallback behavior is testable on CPU hosts. GPU and
hardware-encoder qualification also needs suitable devices and the platform
release matrix.

These fixtures establish Python packaging, FFI contracts, and deterministic API
behavior. They do not establish real-camera stitch quality, every codec's
behavior, cross-platform GPU correctness, or independence from the host's shared
libraries. See the broader [Rust test strategy](../../docs/testing.md) and
[wheel release qualification](../../docs/packaging.md#python-wheels).

Seam-mode coverage exports a generated calibrated recording through each of
`DYNAMIC`, `OPTICAL_FLOW`, and `AI`, then independently decodes each PNG and
checks its dimensions and nonempty image content. An intentionally non-AI build
must report the capability reason and create no output. The tests preserve the
selected configuration; Rust binding tests separately verify its exact core-enum
mapping. Synthetic image differences are not used as evidence of solver
accuracy.

## Housing and restoration coverage

Rebuild the extension after calibration or processor changes. Configuration
tests cover each optical enum, independent automatic defaults, read-only
components, replacement of `StitchConfig.optics` and rejection of old flat
keywords. The job snapshot test passes a probed `OpticalConfig` to a real export
and checks that replacing it after submission leaves the recorded request
intact.

The full suite also checks strict option controls, read-only probe and export
optical reports, and actual AI image exports. Tests reject raw style indices and
exercise all four `UnderwaterColorStyle` presets through inference. Omitting the
style must match an explicit `A`. Independent selected-image exports must reset
temporal state, and zero restoration strength preserves exact output. CI
requires the AI engine on every platform through
`INSTA360_RS_REQUIRE_UNDERWATER_AI=1`. The full Linux and Windows suites,
including 3.15t, require a usable GPU through `INSTA360_RS_REQUIRE_GPU=1`.
Software Vulkan and D3D12/WARP satisfy those checks. macOS runs GPU tests when
Metal is available. The runner reports adapter availability in the job summary,
so a successful macOS run without an adapter does not establish GPU execution.
Installation alone is not the matrix test.

Source and all-feature builds need CMake and a C/C++ compiler for MNN; see
[installation](installation.md). Plain Rust binding tests omit wheel-only
`extension-module`, as before.

On macOS, the Python crate's `build.rs` reserves Mach-O load-command space for
wheel repair. Delocate replaces short `@rpath` dependencies with longer paths to
the bundled libraries. CI verifies both repaired wheels on Apple Silicon.
