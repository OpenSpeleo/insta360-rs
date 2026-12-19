# Continuous integration

[CI](../.github/workflows/ci.yml) owns all test suites and runs on pushes to
`master` and manual dispatch. Pull requests, tag pushes, and pushes to other
branches, including Dependabot branches, do not start CI. To check a branch
before merging, manually dispatch the workflow for that branch. Five test suites
share the Linux x86_64, macOS ARM64 and Windows x86_64 platform matrix. Core
tests and FFmpeg preparation can start immediately. The wheel build depends only
on the FFmpeg producer. The shipping library, CLI and release build, and
numerical references can run in parallel after core tests and FFmpeg preparation
finish. Full prek runs independently once its SDK is available.

Checkouts disable Git LFS smudging. Core, shipping, CLI and installed-wheel
tests fetch the X4, X4 Air, X5 and X6 objects into a pointer-keyed cache and
verify each object's size and SHA-256 against its committed pointer. A changed
catalog can reuse existing objects from the previous cache for that platform.
Wheel producers hydrate the recordings after packaging, so source staging copies
only the small Git pointers. Each Rust feature lane requires its named camera
tests to pass. The wheel runner requires successful per-camera packet/decode and
export tests, including in the Linux Python compatibility matrix. Release
packaging and numerical-only jobs use source-only checkouts. The recordings are
excluded from distributions.
[Local qualification commands](testing.md#camera-recording-corpus).

After every check passes, CI fetches tags and looks for the workspace's exact
`vMAJOR.MINOR.PATCH` version tag on the tested commit. If present, it dispatches
the [release workflow](../.github/workflows/release.yml) at that tag, passing
the CI run ID and attempt. Otherwise CI finishes without releasing. A tag pushed
after CI finishes requires rerunning CI or dispatching CI at that tag.

Release validates the tag and originating CI run before building fresh Linux,
macOS, and Windows distributions. It waits for CI to reach a successful
conclusion, including the final dispatch job, and requires the same repository,
CI workflow, permitted event, commit, and run attempt. Release retains package
build/repair checks and Cargo publication verification; test suites remain in
CI. No CI distribution artifacts are published. See
[release instructions](RELEASE.md) for dispatch, attestations, and recovery.

For Rust publication, the release job uses this repository’s Cargo workspace.
The Python extension has `publish = false`, leaving seven publishable crates.
Cargo packages and verifies all selected crates before its first upload. A
deliberate compilation failure in any crate must therefore leave every crate
unpublished. Separate registry requests can still fail after an earlier upload;
see [release recovery](RELEASE.md#failures-and-retries).

## Compiler and native dependencies

[rust-toolchain.toml](../rust-toolchain.toml) is the authority for the main Rust
compiler. Local Cargo, the shared CI setup action, and every wheel builder use
its channel. Update that file to change the primary compiler everywhere. All
eight workspace members share the committed root `Cargo.lock`, and builds use
`--locked`. Default members are the library and six data crates. Python is
tested explicitly so its media/GPU dependencies do not change the library's
feature boundaries.

The minimum supported compiler is separately declared by
`workspace.package.rust-version` in `Cargo.toml`. It is 1.90 because the locked
`ordered-float` dependency used by the Linux and Windows GPU backends requires
that version. The Linux job runs [`check-msrv.py`](../scripts/ci/check-msrv.py),
which reads that declaration, installs the matching patch release, and checks
all targets and features of the published workspace members with `rustup run`.
It preserves the prepared FFmpeg and compiler environment, lockfile, Cargo
flags, profile, and target directory; the main compiler remains pinned. This is
a compile check on the minimum compiler, while runtime tests and release builds
use the primary compiler.

Windows setup uses the shared `setup-msvc` action to export the x64 developer
environment and pin `CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER` to the absolute
MSVC linker under `VCToolsInstallDir`. Git Bash can otherwise resolve its Unix
`link.exe` first, breaking Cargo build scripts and executables. The native wheel
setup and FrameForge's native SDK/backend setup reuse this action so PowerShell
and Bash builds select the same linker. Action lint checks wiring; a Windows CI
run is required to qualify actual linking. Compiler flags, profiles and packaged
runtimes are unchanged.

Native wheel setup installs MSYS2 packages before exporting that developer
environment. The MSYS2 action uses `path-type: minimal` for package management:
its `paccache` housekeeping invokes `xargs`, which can abort when a large
inherited environment exhausts MSYS argument headroom. Package caching remains
enabled. Afterwards the shared MSVC action still exports the complete compiler
environment and pinned linker; the wheel builder constructs its own native
compiler PATH and uses the action-provided MSYS tools directory. FrameForge's
native SDK setup follows the same order. Actual Windows package-cache saving and
downstream compilation must be qualified on a hosted Windows runner.

Prepare FFmpeg produces one SDK artifact per platform per CI run:
`ffmpeg-linux-x86_64`, `ffmpeg-macos-arm64` and `ffmpeg-windows-x86_64`. The
archive contains the installation prefix, headers, libraries, notices and
verified source downloads. Before upload, every producer checks the source
checksums and compares the archived files and library symlinks with its build.
Each consumer downloads its platform's verified artifact. The producers retain
native build trees through the existing build caching. Their recipe fingerprints
select compatible installed prefixes when inputs change.

Linux prepares FFmpeg in the pinned manylinux image with
`scripts/ci/build-wheel.sh --prewarm`. Linux host jobs relocate pkg-config
metadata with `use-ffmpeg.py`. Container builds use the archive's original
metadata for the `/wheel-cache` mount. On macOS and Windows,
`build-native-wheel.py --prewarm` prepares FFmpeg and x265, plus zlib on
Windows. macOS consumers use `DYLD_FALLBACK_LIBRARY_PATH` with the SDK's
`@rpath` libraries. Windows consumers receive `FFMPEG_DIR` and the SDK's DLL
directory on PATH.

Release requests the platform SDK from the verified source CI run. The wheel
builder can prepare a matching prefix if the artifact expired or the build
environment changed. Cargo builds MNN from the locked `mnn-src` package. Maturin
builds fresh release distributions.

The wheel runtime links the private 10-bit x265 implementation into the public
shared library alongside the 8-bit implementation. The repaired wheel job
requires software Main 10 via `INSTA360_RS_REQUIRE_MAIN10`. It verifies
automatic and forced 10-bit export, decoded samples, AAC packets, and a
ColorPlus 8-bit export with a diagnostic on the same catalog recording.

The separate system `ffmpeg`/`ffprobe` executables generate test fixtures; the
application links the prepared FFmpeg libraries. Fixture generation needs
MPEG-4, AAC, ALAC, AC3, and 10-bit-capable libx265 encoders and lavfi sources.
`check-test-tools.py` requires these capabilities and generates/probes a small
fixture before the suites run. macOS installs Homebrew FFmpeg; Windows installs
the static Chocolatey FFmpeg executables. The prepared SDK itself has no fixture
executables.

Linux requires Mesa software Vulkan and Windows requires a usable D3D12 adapter
(the hosted runner's software WARP adapter can satisfy this), with
`INSTA360_RS_REQUIRE_GPU=1`. Linux and Windows test jobs try to load the NVIDIA
driver library once. If it cannot load, they set
`INSTA360_RS_DISABLE_CUDA_DECODE=1` to skip repeated CUDA probes when opening
preview decoders. Runners with a loadable driver keep automatic CUDA selection.
macOS runs Metal tests when an adapter is available; standard hosted runners are
not treated as guaranteed GPU hosts. The installed Python runner reports GPU
availability in the job summary. An unavailable macOS adapter leaves GPU
execution unqualified even when the all-feature build passes. Licensed
recordings, vendor-oracle comparisons, and physical GPU qualification remain
separate; see [testing.md](testing.md).

Windows x64 MSVC GPU builds embed DXC through `wgpu/static-dxc`; both adapter
discovery and rendering select it explicitly. FXC is not a supported fallback:
it can compile the stitch shader successfully while producing incorrect pixels.
The `mach-dxcompiler-rs` dependency downloads its versioned native archive with
`curl` and extracts it with `tar` on the first build, then reuses Cargo's build
output. Its MSVC archive requires Visual Studio 2022 17.11 or newer and follows
the existing static/dynamic CRT setting. The current upstream build script does
not checksum that native archive; `Cargo.lock` verifies the Rust package only.
No DXC DLL installation or wheel/runtime staging step is needed. Other Windows
targets require a compatible dynamic DXC installation and report GPU
unavailability when it is absent.

Every installed-wheel test job also sets `INSTA360_RS_REQUIRE_UNDERWATER_AI=1`
and `INSTA360_RS_REQUIRE_AI_STITCHING=1`. The runner checks the actual
extension's AquaVision capability and `SeamMode.AI.unavailable_reason()` before
discovering tests. A missing shipped engine fails the job instead of becoming
skipped coverage. Generated-fixture exports execute Dynamic, Optical Flow, and
AI stitching through the installed Python API. Development builds can omit these
requirements to test explicit disabled-feature errors.

## Checks and artifacts

| Job                      | Coverage                                                                                                                                                                                                    |
| ------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Prepare FFmpeg           | Publish the platform SDK for this run                                                                                                                                                                       |
| Full prek                | Both hook configurations, including workspace formatting, all-feature Clippy and CI-script unit tests                                                                                                       |
| Core                     | No-default-feature tests and doctests                                                                                                                                                                       |
| Shipping library         | Strict Clippy and all test targets with `media,gpu,underwater-ai,ai-stitching`                                                                                                                              |
| CLI and release build    | CLI-specific tests with all features, all-feature doctests, optimized library, CLI and example builds. Linux adds feature boundaries, disabled-AI exports, MSRV, API docs and extracted-crate qualification |
| Numerical references     | Four isolated neural references with shipping features, plus the optimized LUT check on Linux                                                                                                               |
| Python wheel             | Binding Rust tests, build and repair of both wheels, installed-wheel tests on standard 3.15 and free-threaded 3.15t, and clean Linux container smoke tests                                                  |
| Python compatibility     | Test the downloaded Linux wheels on standard CPython 3.11–3.15 and free-threaded 3.15t                                                                                                                      |
| Trigger matching release | Dispatch release for the matching tag after every required suite and compatibility job succeeds                                                                                                             |

The shipping suite tests the library features consumed by FrameForge. It also
builds the editable Python package and runs pytest on each platform using the
prepared SDK. A fresh interpreter verifies that the installation can locate the
native libraries after the build environment exits. The CLI suite covers the
additional CLI targets and feature-gated cases. Linux also tests extracted
crates to catch missing or incorrect package contents. FrameForge owns
qualification of its application integration and FFmpeg build.

Each ignored neural reference runs in a fresh process. MNN's process-global CPU
worker pool retains its initial size, so running a reference alongside other
tests could silently clamp a requested thread budget. Each test creates its
largest budget first and verifies the runtime's effective thread counts.

Two isolated GPU checks use strict backend selection, the same numerical
references and tolerances, and repeated session creation/destruction:

- `underwater::model::tests::gpu_varied_tensors_match_complete_reference`
- `seam_ai::tests::gpu_every_flow_value_matches_independent_direct_mnn_reference`

Set `INSTA360_RS_REQUIRE_MNN_GPU=1` to fail if the platform backend is
unavailable. Without it, unavailable GPU support produces an explicit skip;
initialization or numerical failures still fail. These tests assert the actual
Metal/Vulkan session backend, so CPU fallback cannot satisfy GPU coverage. Local
macOS ARM64 execution passed both strict Metal checks with unchanged reference
tolerances. Workflow configuration alone does not establish execution on
Linux/Windows or physical AMD/NVIDIA hardware.

Linux also runs the ignored
`underwater::ilut::tests::exhaustive_optimized_grids_match_scalar_byte_domain`
test in the numerical reference suite using the primary compiler and ordinary
release profile. It compares optimized step-16 LUT application with the scalar
reference across all 16,777,216 RGB inputs. This checks byte equality; it runs
no timing benchmarks and adds no timing threshold to CI.

CI's `python-test-dist-<platform>` artifacts contain both repaired wheels.
`python-test-dist-linux-x86_64` also contains the source distribution.
`rust-crates` contains verified crate archives. Release builds its own
distributions.

| Wheel              | Full suite on every platform | Downloaded Linux artifact    | Clean Linux smoke tests |
| ------------------ | ---------------------------- | ---------------------------- | ----------------------- |
| `cp311-abi3`       | 3.15                         | 3.11, 3.12, 3.13, 3.14, 3.15 | 3.11, 3.15              |
| `cp315-abi3.abi3t` | 3.15, 3.15t                  | 3.15t                        | 3.15, 3.15t             |

The `t` suffix selects free-threaded CPython. Each clean smoke test runs without
system FFmpeg libraries and checks import, both shipped AI capabilities,
probing, decoding, extraction and typing metadata. No GPU is required in those
containers. The shipping job separately exercises the macOS editable
installation on 3.15t.

The read-only token for checking the active GitHub run is scoped to that
release-gate check.

The PyO3 `extension-module` feature is enabled by Maturin when building wheels.
Plain `cargo test --manifest-path src-python/Cargo.toml` leaves that feature off
so Rust test executables can link libpython. The Python extension's release
profile preserves the linker's output on macOS so the Mach-O string table stays
aligned. Linux and Windows wheel producers explicitly strip the extension.

## Local setup and checks

Run these commands from this independent repository’s workspace root. Install
rustup and cargo-binstall using their
[official installation instructions](https://github.com/cargo-bins/cargo-binstall#installation).
On Ubuntu 24.04:

```sh
sudo apt-get update
sudo apt-get install --no-install-recommends -y \
  build-essential cmake pkg-config clang libclang-dev llvm-dev \
  ffmpeg libavcodec-dev libavformat-dev libavutil-dev libswscale-dev \
  mesa-vulkan-drivers libvulkan1 vulkan-tools python3 python3-dev python3-venv
cargo --version # rustup installs the toolchain from rust-toolchain.toml
cargo binstall --no-confirm prek@0.4.14 cargo-machete@0.9.1
prek install
prek run --all-files --show-diff-on-failure
```

These local commands use the distro's FFmpeg development libraries. When none
are discoverable, the Clippy hook can prepare the pinned SDK on Linux x86_64
using Docker. Other Linux architectures require system development libraries or
an explicit `FFMPEG_DIR`. To use the exact source-built Linux FFmpeg libraries,
install Docker, run `bash scripts/ci/build-wheel.sh --prewarm`, and inspect the
installation prefix selected by `.cache/wheel/sdk-prefix.txt`. CI
downloads/extracts that archive and runs `use-ffmpeg.py` to export its
environment through `GITHUB_ENV`.

On macOS, install Xcode or Command Line Tools plus CMake, pkg-config and FFmpeg
development libraries (for example, `brew install cmake pkg-config ffmpeg`). The
Clippy hook selects `SDKROOT` with `xcrun --sdk macosx --show-sdk-path` when it
is unset. This pairs the SDK with the selected developer installation: an
implicit Command Line Tools SDK can otherwise be newer than Xcode's linker and
fail with a TAPI `unknown architecture` error. Explicit `SDKROOT` and other
compiler settings are preserved; no global Xcode selection is changed. For
direct Cargo builds, export the same SDK before compiling native dependencies:

```sh
export SDKROOT="$(xcrun --sdk macosx --show-sdk-path)"
```

Prek discovers [.pre-commit-config.yaml](../.pre-commit-config.yaml) and the
nested [Python configuration](../src-python/.pre-commit-config.yaml). It checks
common file errors, Markdown formatting, YAML, GitHub Actions, Rust formatting,
unused dependencies, and Clippy across all eight workspace members with all
features and warnings denied. Clippy also performs compilation checks. Rust
hooks trigger for manifests and lockfiles as well as Rust sources. The Clippy
hook also runs when its configuration or native setup scripts change. The Python
project adds Ruff lint/format and Bandit. Python tests run separately from
pre-commit, so hooks do not require an installed Python extension. CI caches
tools using both hook configurations. Fix Rust formatting with:

```sh
cargo fmt --all
```

The Clippy hook enters through
[`scripts/ci/run-clippy.py`](../scripts/ci/run-clippy.py), so direct Git and
prek invocations prepare the FFmpeg environment before Cargo. MNN is a normal
optional Cargo dependency and needs no separate preparation. Editable Python
builds and Clippy share
[the FFmpeg discovery logic](../scripts/ci/ffmpeg_build_env.py). Explicit
`FFMPEG_DIR`, pkg-config search/tool settings and explicit vcpkg selections are
preserved, as are system libraries discoverable through pkg-config. Otherwise,
the hook uses the existing wheel SDK recipes (`build-native-wheel.py --prewarm`
on macOS/Windows and `build-wheel.sh --prewarm` on Linux x86_64). It checks the
recipe's current cache identity and reuses a completed matching SDK without
rebuilding or archiving it. `use-ffmpeg.py` owns SDK relocation and
compiler/runtime path exports. Preparing this environment before Cargo starts is
necessary because `ffmpeg-sys-next` builds before this crate's own build script.

The hook runs in the SDK’s locked `native-cmake` environment; macOS also needs
Ninja and pkg-config (`brew install ninja pkg-config`). Windows requires the
MSVC developer environment and MSYS utilities described in `setup-native-wheel`,
including `INSTA360_MSYS_BIN`. First-time SDK preparation downloads verified
FFmpeg/x265 sources and compiles them; subsequent runs reuse the cache. Setup
errors stop before Cargo, and no parent application checkout or global shell
configuration is needed.

To run the same check directly, use
`uv run --project src-python --locked --only-group native-cmake -- python scripts/ci/run-clippy.py`.
Raw
`cargo clippy --workspace --locked --all-targets --all-features -- -D warnings`
still requires a prepared native environment. Runner regression tests are
included in the `scripts/ci` unittest suite.

Original vendor payload directories are excluded from text hooks: formatting
would invalidate their hashes. Rust's bundled-asset tests check their integrity.
The asset manifest and provider code remain covered by hooks. Markdown and
whitespace hooks may rewrite files; review those edits and rerun until clean.

Run the full test/build configuration:

```sh
export XDG_RUNTIME_DIR="$(mktemp -d)"
export VK_LOADER_DRIVERS_SELECT='lvp_icd*'
export INSTA360_RS_REQUIRE_GPU=1
export LIBCLANG_PATH="$(llvm-config --libdir)"
export INSTA360_RS_REQUIRE_MNN_GPU=1
SDK_LIBRARY_FEATURES=media,gpu,underwater-ai,ai-stitching
cargo fmt --all -- --check
cargo clippy --locked --all-targets --features "$SDK_LIBRARY_FEATURES" -- -D warnings
cargo test --locked --all-targets --features "$SDK_LIBRARY_FEATURES"
cargo test --locked --all-targets --no-default-features
cargo test --locked --doc --no-default-features
cargo test --locked --all-features --lib media::cli::
cargo test --locked --all-features --bin insta360-rs
cargo test --locked --all-features --test extraction cli_extract_returns_a_completed_manifest -- --exact
for reference in underwater::ai::tests::aquavision_thread_budget_preserves_numerical_and_temporal_contracts underwater::model::tests::model_varied_tensors_match_complete_reference underwater::model::tests::gpu_varied_tensors_match_complete_reference seam_ai::tests::gpu_every_flow_value_matches_independent_direct_mnn_reference; do
  cargo test --locked --features "$SDK_LIBRARY_FEATURES" --lib "$reference" -- --ignored --exact --nocapture --test-threads=1
done

cargo test --locked --doc --all-features
cargo build --locked --release --lib --bins --examples --all-features
cargo test --locked --release --all-features --lib \
  underwater::ilut::tests::exhaustive_optimized_grids_match_scalar_byte_domain \
  -- --ignored --exact
cargo test --locked --manifest-path src-python/Cargo.toml --all-targets
RUSTDOCFLAGS='-D warnings' cargo doc --locked --no-deps --all-features
python3 scripts/ci/check-packages.py --all-features
python3 -m unittest discover -s scripts/ci -p 'test_*.py' -v
```

The Linux-only feature-boundary checks are:

```sh
for features in '' media gpu cli underwater-ai ai-stitching; do
  cargo check --locked --all-targets --no-default-features --features "$features"
done
cargo test --locked --no-default-features --features media --test decoded_layouts disabled_ai_stitching_fails_
cargo test --locked --no-default-features --features media --test decoded_layouts unavailable_ai_fails_preflight_and_both_exports_before_creating_outputs
python3 scripts/ci/check-msrv.py
```

For fast Python development, build and install a native wheel against system
FFmpeg, then run the complete installed-package tests:

```sh
uv sync --project src-python --locked --no-install-project --group wheel --group wheel-test
. src-python/.venv/bin/activate
wheel_dir="$(mktemp -d)"
maturin build --locked --release --manifest-path src-python/Cargo.toml \
  --compatibility linux --interpreter python --out "$wheel_dir"
python -m installer "$wheel_dir"/*.whl
python -I -X faulthandler src-python/scripts/run-tests.py
```

The same strict test runner is used for manual testing and every installed-wheel
job, including 3.15t. It requires the native extension, fixture tools, software
HEVC encoding, and nonzero test collection before running the suite.

For the actual Linux distribution build, run:

```sh
bash scripts/ci/build-wheel.sh
```

It emits two repaired manylinux_2_28 x86_64 wheels, a source distribution and
runtime source material under `dist/`. Maturin builds both wheels from the
sdist, verifying that the Rust path dependency and embedded resources survived
packaging. See [RELEASE.md](RELEASE.md) for the complete artifact/platform
matrix.

## GitHub setup and maintenance

Enable Actions and allow the referenced actions. CI requires no repository
secrets or publishing permissions. Its final dispatch job receives
`actions: write`; other CI jobs have read-only repository permissions. Master
pushes run Full prek, all five platform suites and the additional Linux Python
compatibility jobs. PR checks are not started automatically, so requiring them
for merging would require a manual CI run on the PR's current commit.

`Swatinem/rust-cache` automatically validates Rust dependencies and build
outputs, retaining workspace artifacts and downloaded crate sources without
manual job/compiler keys. Its additional directories retain prek environments,
native source/build trees, completed SDK copies and container Cargo/rustup
homes. No native build tree is deliberately discarded. Compiler results are
stored directly through sccache's GitHub backend; local caches remain intact.
The prepared FFmpeg artifact supplies all SDK consumers in one CI run and the
corresponding release. GitHub's ref-scoping and eviction rules also apply to the
build caches. A release can restore accessible default-branch entries and build
from a cold cache. See
[GitHub's cache access rules](https://docs.github.com/en/actions/reference/workflows-and-actions/dependency-caching#restrictions-for-accessing-a-cache).

Every Cargo build job also uses the shared `setup-sccache` action, including
Clippy, extracted-package checks, the minimum-Rust check, wheels and Rust
publication. The action selects locked Ninja from the Python project and pins
sccache in [`setup-sccache`](../.github/actions/setup-sccache/action.yml), sets
`RUSTC_WRAPPER` and disables incremental compilation in CI. `cc` uses that
wrapper for the adapter; MNN's CMake build uses a compile-rule launcher covering
C/C++, assembly and Metal Objective-C++. On Windows the launcher converts `/Zi`
and `/ZI` to `/Z7`, including response files, so debug information remains in
cacheable objects. Linking and archiving run directly.

The workflows use `astral-sh/setup-uv` to activate a job-local CPython
environment. The wheel compatibility matrix selects each supported minor
explicitly. uv uses `+gil` for standard 3.14 and 3.15 to distinguish them from
free-threaded builds. CI and release install Python dependencies with
`uv sync --locked` against `src-python/uv.lock`. For each test, uv checks that
the selected wheel is compatible with the interpreter in a fresh environment.
The locked `installer` tool unpacks that exact artifact. The runner checks the
build type and GIL state before import, after import and after the suite so a
native import cannot silently re-enable the GIL. Native build and compiler-cache
actions sync their selected groups into the active environment. The manylinux
builder uses a separate environment with its image-provided Python. CI caches
managed interpreters and uv downloads. After editing dependency declarations,
run `uv lock --project src-python` and commit the manifest and lock together.

Standalone FFmpeg prewarming routes configure probes and codec compilation
through the same compiler cache. Its native zlib and x265 builds use the shared
CMake launcher. Windows resource compilation, including CMake's `cmcldeps` RC
helper, runs unchanged because sccache does not support resource compilers; the
retained native build trees preserve those outputs. Cache activation preserves
the requested sources, features, profiles and explicit toolchains; custom
toolchains must provide equivalent compiler-wrapper coverage.

Compiler results use sccache's GitHub Actions backend directly. CI and release
set `SCCACHE_GHA_VERSION` from the compiling distribution and CPU architecture.
Suites, feature sets, profiles and recipe revisions share that namespace.
Sccache computes each object's identity from its compiler and inputs. The pinned
Mozilla action exports the runtime credentials before the server starts. On
Windows the compiler cache passes long Rust argument lists to rustc through
response files, including the FFmpeg bindings’ codec configuration flags. Direct
mode remains disabled. The configured disk directories remain available when
ordinary local builds select the local backend.

Setup sets `SCCACHE_SKIP_CACHE_CHECK=true` on hosts and forwards it into wheel
containers. The startup capability probe writes the fixed `.sccache_check`
entry. GitHub entries are immutable, and the pinned backend can report a
duplicate reservation as an unexpected error instead of an existing entry;
sccache then stays read-only for that server's lifetime. Skipping this probe
retains the configured read/write mode without changing compiler identities or
discarding caches. Actual compilation, cache-hit and changed-flag checks remain
the verification authority; skipping the probe does not repair service outages
or grant missing permissions. See sccache's
[configuration documentation](https://github.com/mozilla/sccache/blob/v0.21.0/docs/Configuration.md).

Wheel builders unpack the generated sdist with fresh filesystem timestamps
before compiling. The archive has reproducible timestamps, which otherwise allow
Cargo to reuse an older same-version workspace crate from a restored target
directory after its source changes. Cargo targets, native build trees and
sccache remain shared across builds.

The Linux wheel builder mounts the action's checksum-verified Linux musl binary
and forwards the backend selection and runtime credentials by environment name.
The job disables idle shutdown for both daemons so the host keeps its compiler
statistics while the container builds and tests run. Each daemon stops in its
own cleanup step. Both native prewarming and full wheel builds start the
container cache before compilation. They rebase source/toolchain paths inside
the container, report compiler statistics and flush the server before restoring
output ownership. The mounted wheel cache also retains uv downloads and DNF
packages between container builds. Ordinary local wheel builds without CI setup
retain their existing behavior. Host statistics are reported separately. Service
limits can prevent remote cache writes while compilation continues, so restored
Cargo outputs or a successful build alone do not prove compiler-cache hits or
GPU execution.

To qualify cache changes, use isolated temporary source/target/cache paths and
rebuild the same inputs twice, retaining only the compiler cache between builds.
Keep the source path and compiler options fixed, remove only the disposable
target directory, and compare `sccache --show-stats --stats-format=json` after
each build. The warm build must show Rust and native compiler hits; Metal
coverage includes Objective-C++ and assembly. CI normalizes paths under the
workspace and runner temporary directory through `SCCACHE_BASEDIRS`; manylinux
uses its `/build`, `/wheel-target` and `/wheel-cache` paths. This qualification
does not clear normal developer caches or alter their Make configuration.

GitHub Actions use published version tags and updated by Dependabot, alongside
the shared Cargo dependency graph and Python dependencies in
`src-python/pyproject.toml`. Actions monitoring includes local composite action
directories. All three ecosystems are checked weekly. CMake stays below 4 until
x265 supports its removed policies. Run `prek autoupdate` to update hooks,
review the revisions, and rerun all checks. Keep binstall tool versions aligned
when upgrading them. Compiler upgrades belong only in `rust-toolchain.toml`.

Every platform builds and runtime-tests both CI wheels. Release builds fresh
wheels with compilation and repair checks without rerunning the runtime suites.
Linux ARM64, Windows ARM64, musl, PyPy and free-threaded CPython before 3.15 are
outside this build matrix. See [RELEASE.md](RELEASE.md) for registry
configuration and publication from a version tag.

## Optional AI native prerequisite

The core and non-AI modes build without MNN. Enabling `underwater-ai` or
`ai-stitching` activates the exact registry dependency `mnn-src = "=3.6.2"`,
which packages pristine MNN 3.6.2 sources at commit
`7e3c6fb5225d3ccf22807ee641332669df34650d`. CMake and a C/C++ compiler are
required; no separate native prefix or preparation script is needed:

```sh
cargo test --locked --no-default-features --features underwater-ai --lib underwater
```

Cargo builds static MNN with position-independent code and Metal on macOS or
Vulkan on Linux/Windows before compiling this crate's private C++17 adapter.
`DEP_MNN_INCLUDE` supplies matching headers; `mnn-src` owns native linking. The
adapter checks dependency metadata and the actual linked `MNN::getVersion()`
remains checked at runtime. OpenCL, CUDA, OpenMP, training, converters, tools,
KleidiAI and SME2 remain disabled. Windows uses the dynamic MSVC runtime for
both MNN and its adapter. SDK selection and macOS deployment targets remain
caller build inputs.

Both AI features share the adapter and native dependency. Precision, bounded
thread budgets, model decoding, tensor contracts and resource ownership remain
in this crate; [video AI stitching](ai-stitching-model.md) describes its
separate preprocessing and numerical references. The adapter prefers the
platform GPU with `Precision_High`, checks session readiness, and falls back to
CPU when GPU initialization is unavailable. MNN can also execute unsupported
operators on CPU. Inference/transfer errors after initialization remain errors.
CPU thread budgets and GPU tuning modes are configured separately.

Metal uses the system default device. Vulkan uses the first enumerated device;
this may be an integrated or software device rather than the discrete GPU.
Compatible AMD and NVIDIA Vulkan drivers can supply Linux/Windows acceleration,
but each device/driver combination still needs runtime qualification. A selected
GPU session does not imply every operator executes on it.

This crate owns `links = "insta360_mnn"` and forwards MNN's installed notice
directory as `DEP_INSTA360_MNN_LICENSE_DIR` to direct dependents' build scripts.
Applications retain final resource staging and MSVC redistributable packaging.
There are no MNN runtime plugins or shared MNN libraries in this configuration.
Metal uses system frameworks; Vulkan needs the system driver and loader. On
Linux, MNN 3.6.2 opens `libvulkan.so`, not `libvulkan.so.1`, so standalone
applications and wheels require the unversioned loader to be installed (often
provided by `libvulkan-dev`). FrameForge separately stages that loader alias and
its notices in application packages. Windows uses driver-provided
`vulkan-1.dll`. Native driver failures that abort inside MNN cannot be recovered
by the adapter's C++ exception boundary.

Wheel builders stage original notices under `python/insta360_rs/_licenses/mnn/`
and include that tree in wheel license metadata and source distributions.
`scripts/stage-mnn-licenses.py` in the Python project reads the exact package
selected by locked Cargo metadata and its bundled source archive; it neither
compiles native code nor downloads a separate MNN source tree. It preserves
notice paths and bytes and validates the complete compressed stream.

`underwater::mnn_runtime_version()` and Python's `mnn_runtime_version()` report
the linked library version. Rust's
`UnderwaterColorSession::inference_backends()` reports feature/preset session
backends, or `None` for Off; `SeamModel::inference_backend()` reports the seam
session backend. Values are `cpu`, `metal` or `vulkan`, describing the main
pipeline rather than every operator. Existing model tests execute all three
original graphs, every underwater style, temporal processing and complete
independent tensor references. Run the two ignored thread-budget reference tests
in separate processes as documented above: MNN's initial process-global worker
pool cannot grow. Keep numerical references unchanged during packaging
migrations. See [reference provenance](../tests/reference/README.md).
Default-feature tests also check that requesting AI without the feature returns
`MissingCapability`.
