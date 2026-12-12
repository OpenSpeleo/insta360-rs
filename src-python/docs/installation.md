# Installation and native builds

## Requirements

- Release wheels support standard, GIL-enabled CPython 3.11+ and free-threaded
  CPython 3.15+. See [wheel compatibility](#wheel-compatibility).
- A Rust toolchain satisfying `rust-version` in the Cargo manifests, a C/C++
  toolchain, and libclang for FFmpeg bindgen.
- FFmpeg development headers/libraries for `avcodec`, `avformat`, `avutil`, and
  `swscale`, discoverable by `pkg-config` or the ffmpeg-sys build environment.
- CMake for the pinned MNN source crate used by `underwater-ai` and
  `ai-stitching`, enabled by the Python wheel configuration. Cargo builds it
  with the same native toolchain as the adapter.
- `ffmpeg` and `ffprobe` executables for the integration tests. Their fixture
  generator needs lavfi, MPEG-4 video, AAC, and MP4 support. Software HEVC
  export tests require a `libx265` encoder in the FFmpeg libraries linked to
  Python.

The library links to FFmpeg directly. An `ffmpeg` executable alone does not
supply development headers or make a particular encoder available to the
extension. See the Rust [source installation notes](../../README.md#from-source)
for platform-specific FFmpeg prerequisites.

## Local development

From the SDK checkout:

```sh
cd src-python
uv run pytest
```

uv installs pytest and builds the native extension in the project environment.
The editable build honors an existing FFmpeg SDK selection, including
`FFMPEG_DIR`, integrated Windows vcpkg ports and Cargo’s target-specific
`pkg-config` settings. When system discovery finds no FFmpeg, it reuses the SDK
built by the wheel recipe or prepares it once. That recipe uses Xcode on Apple
Silicon, Docker on Linux x86_64, and an MSVC developer shell with MSYS2 tools on
Windows x64. A cold Windows build needs `INSTA360_MSYS_BIN` pointing to the
MSYS2 `usr/bin` directory. The editable installation records where to load the
selected shared libraries when Python starts in a fresh shell. Keep the selected
SDK installed for the lifetime of the editable environment.

Python edits are immediately visible. After changing Rust sources or selecting a
different FFmpeg SDK, rebuild the native extension with
`uv sync --reinstall-package insta360-rs`.

The binding Cargo manifest depends on the Rust crate at `..` and enables its
`media` and `gpu` features. Maturin also enables `underwater-ai` and
`ai-stitching`, which link the independently compiled MNN engine and includes
its notices in release wheels. For a checkout without AI, explicitly override
Maturin features or build a Rust media/GPU consumer without either AI feature.
Keep `src-python` adjacent to the core crate's `src-rust` directory when
building a checkout. The package and import names remain `insta360-rs` and
`insta360_rs` respectively.

## Build installable artifacts

From the SDK root, use the release builder for your platform. It stages the
project and native license files before Maturin creates the source archive.

```sh
# Linux x86_64 with Docker
bash scripts/ci/build-wheel.sh

# macOS ARM64 or Windows x64 with the native build environment configured
python scripts/ci/build-native-wheel.py
```

Each builder writes two repaired wheels to `dist/`. The source archive contains
the core Rust source, embedded resources, Python source and stubs, tests, and
documentation. Maturin rewrites path dependencies so an extracted source archive
can build independently of the original checkout. The wheel contains `_native`,
the Python wrapper, `__init__.pyi`, `py.typed`, and the license/notice metadata.
It has no Python runtime dependencies.

Use the [complete test runner](testing.md) to inspect the artifacts, rebuild the
source archive, and exercise installed FFI on multiple interpreters.

## Wheel compatibility

Each supported platform has two wheels. A compatible installer automatically
selects a wheel for your CPython interpreter and its architecture.

| Filename tags      | Standard CPython | Free-threaded CPython |
| ------------------ | ---------------- | --------------------- |
| `cp311-abi3`       | 3.11 and later   | Unsupported           |
| `cp315-abi3.abi3t` | 3.15 and later   | 3.15 and later        |

The second filename combines two
[compatibility tags](https://packaging.python.org/en/latest/specifications/platform-compatibility-tags/).
Its `WHEEL` metadata lists `cp315-abi3` and `cp315-abi3t` separately, each with
the platform suffix. The same binary therefore works with both standard 3.15 and
free-threaded 3.15t. Free-threaded 3.13 and 3.14 have no compatible release
wheel.

[`Cargo.toml`](../Cargo.toml) enables PyO3's `abi3-py311` and `abi3t-py315`
features. [`pyproject.toml`](../pyproject.toml) sets the package minimum to
`>=3.11`. The wheel tags narrow that requirement for each binary.

The platform suffix must match Linux x86_64 (manylinux_2_28), macOS ARM64 or
Windows x86_64 (`win_amd64`). PyPy and 32-bit interpreters are unsupported. See
[testing](testing.md#pre-commit-hooks-and-ci) for the combinations CI runs.

## Runtime portability

A local development wheel can depend on the host's FFmpeg shared libraries.
Successful installation in a fresh virtual environment proves Python packaging
and native loading on that host; it does not prove that libraries are bundled.
Before distributing wheels to other machines, repair their shared-library
dependencies and test on clean hosts as described in
[packaging](../../docs/packaging.md#python-wheels). Target platforms are macOS
ARM64, Windows x86_64, and manylinux x86_64.

Project code is Apache-2.0. Bundled resources retain their original licensing;
see [NOTICE](../NOTICE.md) and the
[asset inventory](../../docs/sdk-provenance.md). Redistributed FFmpeg libraries
also need their corresponding third-party notices.

## Troubleshooting

| Symptom                                    | Action                                                                                                               |
| ------------------------------------------ | -------------------------------------------------------------------------------------------------------------------- |
| `No module named insta360_rs`              | Install into the interpreter running the tests; use `python -m pip` and print `sys.executable`.                      |
| `_native` fails to load a shared library   | Check FFmpeg discovery at build time and loader paths at runtime. Rebuild or repair the wheel for the intended host. |
| `pkg-config` cannot find FFmpeg            | Install development libraries and expose their `.pc` files with `PKG_CONFIG_PATH`.                                   |
| `MissingCapabilityError` on stitched video | Use `audio=AudioPolicy.DROP`, inspect `capabilities().hevc_encoders`, and review the error message.                  |
| `GpuUnavailableError`                      | Select `ProcessingBackend.CPU` or install a compatible GPU driver; explicit GPU mode does not fall back.             |
| Rust changes seem ignored                  | Rebuild and reinstall the extension, then start a fresh Python process.                                              |
