#!/usr/bin/env bash
# Build both repaired Linux wheels from one sdist, with a reproducible FFmpeg runtime.
set -euo pipefail

# Validate prepared FFmpeg prefixes against the native recipe and builder image.
# Rust/Python dependency and wheel-packaging changes do not rebuild FFmpeg.
wheel_image=quay.io/pypa/manylinux_2_28_x86_64@sha256:a68affc83eb85ea2d53c3ae9a72166148da53633b0a0e78b09b4ada08d958f5e
native_cache_key() {
    local scripts_dir=$1
    {
        cat "$scripts_dir/build-ffmpeg.sh" "$scripts_dir/ffmpeg-runtime-config.sh" || return 1
        printf '%s\n' "$wheel_image"
    } | {
        if command -v sha256sum >/dev/null; then
            sha256sum
        else
            shasum -a 256
        fi
    } | cut -d ' ' -f 1
}

if [[ "${1:-}" != "--container" && "${1:-}" != "--container-prewarm" ]]; then
    repo_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
    case "${1:-}" in
        "") container_mode=--container ;;
        --prewarm) container_mode=--container-prewarm ;;
        --cache-key) native_cache_key "$repo_dir/scripts/ci"; exit 0 ;;
        --image) printf '%s\n' "$wheel_image"; exit 0 ;;
        *) printf 'Usage: bash scripts/ci/build-wheel.sh [--prewarm|--cache-key|--image]\n' >&2; exit 2 ;;
    esac
    mkdir -p "$repo_dir/dist" "$repo_dir/.cache/wheel" "$repo_dir/target/wheel-build"
    compiler_cache_args=()
    if [[ -n "${INSTA360_SCCACHE_ROOT:-}" ]]; then
        # setup-sccache pins the checksum-verified Linux musl executable, which
        # runs on this older manylinux image without inheriting host glibc.
        if [[ $(uname -s) != Linux || $(uname -m) != x86_64 || ! -x ${SCCACHE_PATH:-} ]]; then
            echo 'Cached manylinux builds require setup-sccache on a Linux x86_64 host.' >&2
            exit 2
        fi
        mkdir -p "$INSTA360_SCCACHE_ROOT/manylinux"
        compiler_cache_args=(
            --mount "type=bind,source=$SCCACHE_PATH,target=/usr/local/bin/sccache,readonly"
            --mount "type=bind,source=$INSTA360_SCCACHE_ROOT/manylinux,target=/compiler-cache"
            --env INSTA360_SCCACHE_ENABLED=1
            --env SCCACHE_PATH=/usr/local/bin/sccache
            --env "SCCACHE_CACHE_SIZE=${SCCACHE_CACHE_SIZE:-1G}"
            --env SCCACHE_IDLE_TIMEOUT
            --env SCCACHE_GHA_ENABLED
            --env SCCACHE_SKIP_CACHE_CHECK
            --env ACTIONS_CACHE_SERVICE_V2
            --env ACTIONS_RESULTS_URL
            --env ACTIONS_RUNTIME_TOKEN
        )
    fi
    exec docker run --rm --platform linux/amd64 \
        --mount "type=bind,source=$repo_dir,target=/source,readonly" \
        --mount "type=bind,source=$repo_dir/dist,target=/dist" \
        --mount "type=bind,source=$repo_dir/.cache/wheel,target=/wheel-cache" \
        --mount "type=bind,source=$repo_dir/target/wheel-build,target=/wheel-target" \
        --env "INSTA360_WHEEL_IMAGE=$wheel_image" \
        --env "INSTA360_WHEEL_UID=$(id -u)" \
        --env "INSTA360_WHEEL_GID=$(id -g)" \
        --env "INSTA360_WHEEL_JOBS=${INSTA360_WHEEL_JOBS:-2}" \
        "${compiler_cache_args[@]}" \
        "$wheel_image" bash -c \
        'cp /source/scripts/ci/build-wheel.sh /tmp/build-wheel.sh; exec bash /tmp/build-wheel.sh "$1"' \
        -- "$container_mode"
fi

[[ $(uname -m) == x86_64 ]]
finish() {
    local status=$?
    if [[ ${compiler_cache_started:-0} == 1 ]]; then
        sccache --show-stats --stats-format=json || status=1
        sccache --stop-server || status=1
    fi
    if [[ ${INSTA360_SCCACHE_ENABLED:-0} == 1 ]]; then
        chown -R "$INSTA360_WHEEL_UID:$INSTA360_WHEEL_GID" /compiler-cache || status=1
    fi
    chown -R "$INSTA360_WHEEL_UID:$INSTA360_WHEEL_GID" /dist /wheel-cache /wheel-target || status=1
    exit "$status"
}
trap finish EXIT

# Keep toolchains and Cargo artifacts separate from native host builds.
export CARGO_HOME=/wheel-cache/cargo
export RUSTUP_HOME=/wheel-cache/rustup
export UV_CACHE_DIR=/wheel-cache/uv
export UV_PYTHON_INSTALL_DIR=/wheel-cache/python
export CARGO_TARGET_DIR=/wheel-target
export CARGO_BUILD_JOBS=$INSTA360_WHEEL_JOBS
export PATH="$CARGO_HOME/bin:/opt/python/cp311-cp311/bin:$PATH"

# Snapshot inputs before long native builds. A local edit to the mounted source
# must not replace a running script or change the package halfway through.
mkdir -p /build/source
tar -C /source --exclude=.git --exclude=target --exclude=.cache \
    --exclude=dist --exclude=.venv --exclude=__pycache__ \
    --exclude='src-python/python/insta360_rs/_native*.so' \
    --exclude='src-python/python/insta360_rs/_native*.pyd' -cf - . |
    tar -C /build/source -xf -

native_key=$(native_cache_key /build/source/scripts/ci)
export INSTA360_FFMPEG_PREFIX="/wheel-cache/native/$native_key/prefix"
export PKG_CONFIG_PATH="$INSTA360_FFMPEG_PREFIX/lib/pkgconfig"
export LD_LIBRARY_PATH="$INSTA360_FFMPEG_PREFIX/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
prefix=$INSTA360_FFMPEG_PREFIX
downloads=/wheel-cache/downloads
build_dir=$(dirname "$prefix")/build
# shellcheck source=scripts/ci/ffmpeg-runtime-config.sh
source /build/source/scripts/ci/ffmpeg-runtime-config.sh
if [[ ${INSTA360_SCCACHE_ENABLED:-0} == 1 ]]; then
    export SCCACHE_DIR=/compiler-cache SCCACHE_DIRECT=false
    export SCCACHE_GHA_ENABLED=${SCCACHE_GHA_ENABLED:-false}
    # Setting GHA_VERSION enables remote caching even when GHA_ENABLED is false.
    # Local container builds must still be able to use their disk cache alone.
    case "${SCCACHE_GHA_ENABLED,,}" in
        true|on|1)
            # shellcheck source=/dev/null
            source /etc/os-release
            export SCCACHE_GHA_VERSION="${ID}-x64"
            echo "sccache namespace: $SCCACHE_GHA_VERSION"
            ;;
    esac
    export SCCACHE_BASEDIRS=/build:/wheel-target:/wheel-cache
    sccache --start-server
    compiler_cache_started=1
fi
bash /build/source/scripts/ci/build-ffmpeg.sh
python - <<'PY'
import ctypes
import os

codec = ctypes.CDLL(os.environ["INSTA360_FFMPEG_PREFIX"] + "/lib/libavcodec.so")
codec.avcodec_find_encoder_by_name.restype = ctypes.c_void_p
assert codec.avcodec_find_encoder_by_name(b"libx265"), "HEVC software encoder missing"
PY

if [[ "${1:-}" == "--container-prewarm" ]]; then
    printf 'native/%s/prefix\n' "$native_key" > /wheel-cache/sdk-prefix.txt
    # Rewrite archive member names, preserving relative library symlink targets.
    tar --create --gzip --file /dist/ffmpeg-sdk.tar.gz \
        --directory /wheel-cache --transform 'flags=r;s,^,.cache/wheel/,' \
        "native/$native_key/prefix" downloads sdk-prefix.txt
    exit 0
fi

dnf install -y --setopt=install_weak_deps=False --setopt=keepcache=True \
    --setopt=cachedir=/wheel-cache/dnf clang clang-libs cmake
toolchain=$(python - <<'PY'
from pathlib import Path
import tomllib

print(tomllib.loads(Path("/build/source/rust-toolchain.toml").read_text())["toolchain"]["channel"])
PY
)
export RUSTUP_TOOLCHAIN=$toolchain
if [[ ! -x "$CARGO_HOME/bin/rustup" ]]; then
    curl --fail --location --retry 3 https://sh.rustup.rs -o /tmp/rustup-init.sh
    bash /tmp/rustup-init.sh -y --profile minimal --default-toolchain none
fi
rustup toolchain install "$toolchain" --profile minimal --no-self-update

export UV_PROJECT_ENVIRONMENT=/build/wheel-tools
uv sync --project /build/source/src-python --locked --only-group wheel --python 3.11
export PATH="$UV_PROJECT_ENVIRONMENT/bin:$PATH"
if [[ ${INSTA360_SCCACHE_ENABLED:-0} == 1 ]]; then
    export RUSTC_WRAPPER=sccache CARGO_INCREMENTAL=0
    export CMAKE_GENERATOR=Ninja CMAKE_TOOLCHAIN_FILE=/build/source/scripts/ci/sccache.cmake
fi

notices=/build/source/src-python/python/insta360_rs/_licenses
mkdir -p "$notices/sources" /dist/sources
cp "$INSTA360_FFMPEG_PREFIX/share/insta360-rs/"*.txt "$notices/"
cp /build/source/scripts/ci/build-{wheel,ffmpeg}.sh /build/source/scripts/ci/build-sdist-wheel.py "$notices/sources/"
cp /build/source/scripts/ci/{ffmpeg-runtime-config.sh,wheel_artifacts.py} "$notices/sources/"
cp /build/source/src-python/{pyproject.toml,uv.lock} "$notices/sources/"
cp "$downloads/$ffmpeg_archive" "$downloads/$x265_archive" "$notices/sources/"
cp "$notices/sources/"* /dist/sources/
{
    printf 'Build image: %s\n' "$INSTA360_WHEEL_IMAGE"
    rustc --version
    cargo --version
    python -m maturin --version
    gcc --version
    /usr/bin/cmake --version
} > "$notices/BUILD-ENVIRONMENT.txt"

# These files exist only in the release staging directory. Register their
# licenses in wheel metadata without imposing generated files on local builds.
python /build/source/src-python/scripts/stage-mnn-licenses.py "$notices/mnn" \
    --manifest-path /build/source/Cargo.toml
python /build/source/src-python/scripts/stage-project-licenses.py /build/source/src-python --runtime
cd /build/source/src-python
python /build/source/scripts/ci/build-sdist-wheel.py --strip \
    --compatibility linux --out /build/unrepaired
for wheel in /build/unrepaired/*.whl; do
    auditwheel repair --plat manylinux_2_28_x86_64 --wheel-dir /dist "$wheel"
done
cp /build/unrepaired/*.tar.gz /dist/

cd /build/source/scripts/ci
python - "$ffmpeg_archive" "$x265_archive" <<'PY'
from pathlib import Path
import sys
import zipfile

from wheel_artifacts import verify_wheels

for wheel in verify_wheels(Path("/dist"), ["manylinux_2_28_x86_64"]):
    with zipfile.ZipFile(wheel) as archive:
        names = archive.namelist()
        for library in ("libavcodec", "libavformat", "libavutil", "libswscale", "libx265"):
            assert any(".libs/" in name and library in name for name in names), library
        for filename in ("FFMPEG-LICENSE.txt", "X265-LICENSE.txt", "SOURCES.txt",
                         "mnn/MNN-LICENSE.txt", "mnn/mnn/3rd_party/half/LICENSE.txt",
                         "mnn/mnn/3rd_party/lic/flatbuffer_license",
                         "mnn/mnn/3rd_party/lic/skia_license",
                         "mnn/mnn/3rd_party/lic/tensorflow_license"):
            assert any(".dist-info/licenses/" in name and name.endswith(filename)
                       for name in names), filename
        for filename in (*sys.argv[1:], "ffmpeg-runtime-config.sh"):
            assert any("/_licenses/sources/" in name and name.endswith(filename)
                       for name in names), filename
    print(f"Verified repaired wheel and bundled runtime notices: {wheel.name}")
PY
