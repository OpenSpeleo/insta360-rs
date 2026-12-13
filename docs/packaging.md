# Packaging

## Rust crate and bundled resources

The core Rust library and CLI live under `src-rust/`; the root `Cargo.toml`
declares their paths explicitly. Cargo-based builds, tests, formatting, and CI
resolve these paths through the manifest. The Python extension lives in
`src-python/`, with its Rust glue in `src-python/src/`. These packages and all
six data crates form one Cargo workspace with a shared root `Cargo.lock`.

The main crate contains source, tests, examples, documentation, the project
license, the notice file, and the combined asset manifest. Six unconditional
data dependencies contain all 48 licensed Insta360/Studio payloads:

| Crate                                   | Repository directory         | Contents                                                                                      | Files |
| --------------------------------------- | ---------------------------- | --------------------------------------------------------------------------------------------- | ----: |
| `insta360-rs-data-core`                 | `data/core/`                 | Four LUTs, camera settings, accessory classifiers, desktop model catalog, sharpening settings |    28 |
| `insta360-rs-data-underwater-model-a`   | `data/underwater-model-a/`   | First original-byte part of model 197                                                         |     1 |
| `insta360-rs-data-underwater-model-b`   | `data/underwater-model-b/`   | Second original-byte part of model 197                                                        |     1 |
| `insta360-rs-data-underwater-resources` | `data/underwater-resources/` | Model 198, vector database, manifest and four styles                                          |     8 |
| `insta360-rs-data-ai-stitch-video`      | `data/ai-stitch-video/`      | Studio video model 13001 and complete five-file CoreML reference group                        |     6 |
| `insta360-rs-data-enhancement`          | `data/enhancement/`          | ColorPlus, deflicker, two defringe variants, JPEG denoise                                     |     5 |

The split keeps each compressed `.crate` below the strict 10,000,000-byte
publication budget. The payloads occupy 55,105,442 bytes (about 53 MiB)
uncompressed. Splitting model 197 preserves its exact original bytes; both part
hashes and the reassembled source hash are verified. Supplied recordings, vendor
executables, and vendor libraries remain outside the packages.

The dependency-free `no_std` data crates embed original files with
`include_bytes!` and expose immutable `PAYLOADS` slices. `BundledAssetProvider`
searches all six slices and reads the combined `model-bundle.json` with
`include_str!`. The embedded resources are available directly at runtime.
Applications using the bundled provider include these payloads in their binary;
loading an asset allocates only that requested payload. Existing directory and
in-memory providers remain available for application-controlled replacements.

The main crate inherits both `path` and exact `version` dependency requirements
from the root `[workspace.dependencies]` table. Local development resolves the
checked-in data crates; published consumers resolve the matching registry
versions. Exact pins bind the library's manifest to the expected payload set.
The data crates do not depend on the library. Their own subset manifests
preserve standalone provenance, and the library's tests require their union to
equal the public manifest with no duplicate payload paths.

Every data package includes its own license and notice. The data bytes remain
intact, including line endings and the complete Studio CoreML group. The
optional underwater AI processor executes its verified models through an
independent MNN 3.6.2 build with Metal on macOS or Vulkan on Linux/Windows and
CPU fallback. The `ai-stitching` feature shares that engine for model 13001
inference with qualified cylindrical belt preparation, bidirectional confidence
checks and shared CPU/GPU flow compositing. Other bundled learned models remain
unavailable.

`BundledAssetProvider::manifest()` validates descriptors and complete model
groups. The existing `load_verified` methods check payload length and SHA-256.
Runtime selection through `load_verified_for` and `load_verified_group_for`
continues to require explicit algorithm qualification; copying assets does not
qualify their preprocessing or inference.

The color consumer uses the camera-matched X5 or X6 I-Log CUBE in image and
video exports and supports all four CUBEs through explicit RGB/GPU APIs. See
[runtime asset usage](asset-usage.md) for selection rules and the other
resources' remaining integration requirements.

Git ignores `.DS_Store` at every depth. Cargo's explicit `include` lists bypass
Git ignore rules, so each crate ends its list with `!**/.DS_Store`. Python
packaging excludes the same filename separately.

Every copied file preserves its original bytes, including text line endings.
Pre-commit excludes vendor payload directories from whitespace and EOF rewrites.
The `catalog/model_info.json` payload joins the six original Studio JSON
literals without their NUL separators. Vendor payload directories are excluded
from the common file hooks, including JSON parsing; bundled-asset tests validate
their integrity, and JSON consumers validate the resources they use. The bundle
manifest remains covered by JSON checks. Git attributes alone do not stop
formatters from changing working-tree bytes. Source paths and releases are
recorded in the manifest, and whole-file source/stored hashes match;
original-byte parts additionally retain their whole-source hash. The
[literal copy inventory](sdk-provenance.md) describes the vendor and Studio
sources. The project Apache-2.0 license covers project-authored code; the
original Insta360 data resources retain their vendor licensing.

Before publishing:

```sh
cargo package --manifest-path data/core/Cargo.toml --list
cargo package --manifest-path data/ai-stitch-video/Cargo.toml --list
cargo package --manifest-path data/enhancement/Cargo.toml --list
cargo package -p insta360-rs --list
python3 scripts/ci/check-packages.py --all-features
```

Archive extraction retains the data safety filter and leaves timestamps at the
time of extraction. Cargo normalizes archive timestamps for reproducible
distribution. Restoring them can make updated model bytes or the native MNN
adapter look older than a previous build in the shared target. The check uses
the extracted source and keeps the cached dependencies available.

The verifier builds and tests extracted archives, including six data crates, and
rejects any archive at or above 10,000,000 bytes. See [releases](RELEASE.md) for
the initial unpublished-dependency check and publication ordering.

## Python wheels

Each of manylinux_2_28 x86_64, macOS ARM64 and Windows x86_64 gets two repaired
wheels from the source distribution. `cp311-abi3` keeps standard CPython 3.11+
support. `cp315-abi3.abi3t` allows one binary to run on both standard and
free-threaded CPython 3.15+. See the
[wheel compatibility table](../src-python/docs/installation.md#wheel-compatibility)
for filename tags and interpreter/platform exclusions. Every platform tests both
wheels in CI. Linux also runs the full interpreter matrix.

The builders unpack one sdist and select a separate build interpreter for each
Maturin invocation. Standard 3.11 produces the baseline wheel. Standard 3.15
selects PyO3's free-threading-compatible stable ABI even when the build
interpreter has the GIL. Both wheels declare `Requires-Python: >=3.11`.

After validating the successful CI run for the tagged commit, `release.yml`
builds fresh wheels and a source distribution; it does not publish CI's package
artifacts or repeat test suites. All release platforms build and repair wheels
before either registry job can start. See [CI](CI.md) for checks and
[releases](RELEASE.md) for registry configuration and publication.

Maturin includes the library and six transitive data crates in each source
distribution. The Python distribution verifier checks all 48 payload hashes,
package manifests, and notices before rebuilding and testing an installed wheel.
The Rust package split does not reduce wheel size or require users to install
separate Python data packages. Maturin derives the Python version and author
from the inherited Cargo metadata; its source archives include the workspace
metadata needed to rebuild independently.

The Python extension enables `insta360-rs/media` and `gpu`; wheel builds also
enable `underwater-ai` and `ai-stitching` and statically link the pinned
independent MNN engine, using Metal on macOS or Vulkan on Linux/Windows with CPU
fallback at initialization. `ProcessingBackend.AUTO` separately controls the
image renderer and reruns the complete operation with CPU rendering after a
typed renderer GPU failure. It does not select the MNN inference backend. Do not
label a wheel release-qualified for GPU until its Metal, D3D12, or Vulkan path
passes the corresponding real-X5 and clean GPU-less-host matrix.

Release wheels must bundle the same capability-pruned shared FFmpeg runtime used
at link time and repair loader paths with the platform-native wheel tool:
`delocate` on macOS, `delvewheel` on Windows, and `auditwheel` on Linux. CI's
Linux test wheels receive clean-container checks for import, `capabilities()`,
and generated-fixture probing. Clean-host runtime qualification of release
wheels on every supported platform remains separate from automated build and
repair checks.

FFmpeg's license/configuration and transitive shared-library notices must ship
with wheel metadata. The Rust dependency includes the licensed resource bundle;
the Python API exposes explicit underwater restoration options, with the asset
provider remaining a Rust API. MNN license and third-party notices accompany its
independently compiled static engine. Vendor runtime libraries are not linked or
bundled. Wheel packaging includes the crate `NOTICE.md` or an equivalent notice
carrying the same resource provenance and vendor-license attribution.
