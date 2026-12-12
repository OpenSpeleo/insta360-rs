"""Build both distributions, rebuild the sdist, and test isolated installations.

uv installs the locked build backend in isolation. Cargo needs FFmpeg development
libraries; ffmpeg and ffprobe generate test media.
"""

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import sysconfig
import tarfile
import tempfile
import zipfile
from email.parser import BytesParser
from pathlib import Path

PACKAGE = Path(__file__).resolve().parents[1]
BASELINE_ABI = "cp311-abi3"
DUAL_ABI = "cp315-abi3.abi3t"
BUILD_PYTHONS = {BASELINE_ABI: "3.11", DUAL_ABI: "3.15+gil"}
TEST_PYTHONS = ("3.11", "3.12", "3.13", "3.14", "3.15", "3.15t")
MNN_NOTICES = (
    "mnn/MNN-LICENSE.txt",
    "mnn/mnn/3rd_party/half/LICENSE.txt",
    "mnn/mnn/3rd_party/lic/flatbuffer_license",
    "mnn/mnn/3rd_party/lic/skia_license",
    "mnn/mnn/3rd_party/lic/tensorflow_license",
)


def run(*command, cwd=None, env=None, timeout=None):
    print("+", *map(str, command), flush=True)
    subprocess.run(
        list(map(str, command)), cwd=cwd, env=env, timeout=timeout, check=True
    )


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def copy_source(workspace, destination):
    """Exclude editable extensions only from the Python package."""
    development = shutil.ignore_patterns(
        ".git", "target", ".cache", "dist", ".venv", "__pycache__", ".DS_Store"
    )
    extensions = shutil.ignore_patterns("_native*.so", "_native*.pyd")

    def ignore(directory, names):
        ignored = development(directory, names)
        if Path(directory) == workspace / "src-python" / "python" / "insta360_rs":
            ignored.update(extensions(directory, names))
        return ignored

    shutil.copytree(
        workspace,
        destination,
        ignore=ignore,
    )


def stage_source(workspace, destination):
    copy_source(workspace, destination)
    package = destination / "src-python"
    notices = package / "python" / "insta360_rs" / "_licenses"
    notices.mkdir(parents=True, exist_ok=True)
    run(
        sys.executable,
        Path(__file__).with_name("stage-mnn-licenses.py"),
        notices / "mnn",
        "--manifest-path",
        destination / "Cargo.toml",
    )
    # Use the same notice paths as release builders. Root Cargo and Python
    # LICENSE.md files otherwise collide in Maturin's workspace source archive.
    run(
        sys.executable,
        Path(__file__).with_name("stage-project-licenses.py"),
        package,
        "--runtime",
    )
    return package


def verify_recording_exclusion(names):
    for name in names:
        require(
            not (
                "tests/fixtures/recordings/" in name and name.lower().endswith(".insv")
            ),
            f"Published archive contains a camera recording: {name}",
        )


def check_metadata(data, version):
    metadata = BytesParser().parsebytes(data)
    require(metadata.get_all("Name") == ["insta360-rs"], "Incorrect distribution name")
    require(metadata.get_all("Version") == [version], "Incorrect distribution version")
    require(metadata.get_all("Requires-Python") == [">=3.11"], "Incorrect Python floor")
    require(metadata["License-Expression"] == "Apache-2.0", "Incorrect license")


def check_wheel(path, expected_abi=None):
    parts = path.stem.split("-")
    require(
        path.suffix == ".whl" and len(parts) == 5 and parts[0] == "insta360_rs",
        f"Unexpected wheel filename: {path.name}",
    )
    _, version, python, abis, platforms = parts
    abi = f"{python}-{abis}"
    require(
        abi in (BASELINE_ABI, DUAL_ABI) and expected_abi in (None, abi),
        f"Unexpected wheel ABI: {path.name} (expected {expected_abi or 'a supported ABI'})",
    )
    expected_tags = {
        f"{python}-{family}-{platform}"
        for family in abis.split(".")
        for platform in platforms.split(".")
    }
    with zipfile.ZipFile(path) as archive:
        names = archive.namelist()
        verify_recording_exclusion(names)
        for filename in ["__init__.py", "__init__.pyi", "py.typed"]:
            require(f"insta360_rs/{filename}" in names, f"Wheel lacks {filename}")
        extensions = [
            name
            for name in names
            if name.startswith("insta360_rs/_native.")
            and name.endswith((".so", ".pyd"))
        ]
        require(len(extensions) == 1, f"Expected one native extension: {extensions}")
        if platforms.startswith("win_"):
            suffix = r"\.pyd"
        elif abi == DUAL_ABI:
            suffix = r"\.abi3t(?:-[\w-]+)?\.so"
        else:
            suffix = r"\.abi3\.so"
        require(
            re.fullmatch(r"insta360_rs/_native" + suffix, extensions[0]),
            f"Unexpected extension for {abi}: {extensions[0]}",
        )
        for filename in ["LICENSE.md", "NOTICE.md"]:
            require(
                any(name.endswith("/" + filename) for name in names),
                f"Wheel lacks {filename}",
            )
        for filename in MNN_NOTICES:
            require(
                any(
                    ".dist-info/licenses/" in name and name.endswith("/" + filename)
                    for name in names
                ),
                f"Wheel lacks runtime license {filename}",
            )
        dist_info = f"insta360_rs-{version}.dist-info"
        for filename in ["METADATA", "WHEEL"]:
            require(
                [name for name in names if name.endswith(f".dist-info/{filename}")]
                == [f"{dist_info}/{filename}"],
                f"Expected one {dist_info}/{filename}",
            )
        check_metadata(archive.read(f"{dist_info}/METADATA"), version)
        wheel = BytesParser().parsebytes(archive.read(f"{dist_info}/WHEEL"))
        require(wheel["Root-Is-Purelib"] == "false", "Native wheel marked pure Python")
        tags = wheel.get_all("Tag", [])
        require(
            sorted(tags) == sorted(expected_tags),
            f"WHEEL tags {tags} disagree with {path.name}",
        )
        require(
            not any(
                "/.venv/" in name or "/tests/" in name or "/__pycache__/" in name
                for name in names
            ),
            "Wheel contains development artifacts",
        )


def check_sdist_metadata(archive, version):
    expected = f"insta360_rs-{version}/PKG-INFO"
    entries = [
        item
        for item in archive.getmembers()
        if item.name.count("/") == 1 and item.name.endswith("/PKG-INFO")
    ]
    require(
        len(entries) == 1 and entries[0].name == expected and entries[0].isfile(),
        f"Expected one regular {expected}",
    )
    with archive.extractfile(entries[0]) as source:
        check_metadata(source.read(), version)


def check_sdist(path, destination):
    with tarfile.open(path) as archive:
        version = path.name.removeprefix("insta360_rs-").removesuffix(".tar.gz")
        check_sdist_metadata(archive, version)
        # Do not depend on the Python 3.12+ extraction-filter API: the package's
        # minimum supported interpreter is 3.11. Only regular files/directories
        # inside one archive root are accepted.
        names = archive.getnames()
        verify_recording_exclusion(names)
        require(
            not any(
                "/python/insta360_rs/_native." in name
                and name.endswith((".so", ".pyd"))
                for name in names
            ),
            "Source distribution contains an editable extension",
        )
        for member in archive.getmembers():
            target = (destination / member.name).resolve()
            require(
                target.is_relative_to(destination.resolve()), "Unsafe sdist member path"
            )
            require(
                member.isfile() or member.isdir(), "Unexpected sdist link/special file"
            )
        for filename in [
            "pyproject.toml",
            "python/insta360_rs/__init__.pyi",
            "python/insta360_rs/py.typed",
            "docs/README.md",
            "tests/test_public_api.py",
            "scripts/test.py",
            "scripts/run-tests.py",
            "scripts/stage-project-licenses.py",
            *(f"python/insta360_rs/_licenses/{name}" for name in MNN_NOTICES),
        ]:
            require(
                any(name.endswith("/" + filename) for name in names),
                f"Source distribution lacks {filename}",
            )
        require(
            not any(
                any(
                    part in name
                    for part in (
                        "/.venv/",
                        "/dist/",
                        "/__pycache__/",
                        "/.cache/",
                        "/target/",
                    )
                )
                for name in names
            ),
            "Source distribution contains build artifacts",
        )
        for member in archive.getmembers():
            target = destination / member.name
            if member.isdir():
                target.mkdir(parents=True, exist_ok=True)
            else:
                target.parent.mkdir(parents=True, exist_ok=True)
                with archive.extractfile(member) as source, target.open("wb") as output:
                    shutil.copyfileobj(source, output)
    roots = list(destination.iterdir())
    require(len(roots) == 1, "Source distribution must have one root")
    root = roots[0]
    require(
        (root / "tests/fixtures/recordings.json").is_file(),
        "Source distribution lacks the recording catalog used by its Python tests",
    )
    for filename in ("editable_backend.py", "editable_windows.py"):
        require(
            (root / "scripts" / filename).is_file(),
            f"Source distribution lacks scripts/{filename} beside its root pyproject",
        )
    manifests = list(root.rglob("src-rust/assets/model-bundle.json"))
    require(len(manifests) == 1, "Source distribution must have one asset manifest")
    manifest = manifests[0]
    # Payloads live in six transitive data crates. Verify the complete bundle
    # without depending on Maturin's directory layout for path dependencies.
    data_manifests = [
        (path, json.loads(path.read_text(encoding="utf-8")))
        for path in root.rglob("model-bundle.json")
        if path != manifest
    ]
    payload_roots = []
    for name in (
        "insta360-rs-data-core",
        "insta360-rs-data-ai-stitch-video",
        "insta360-rs-data-enhancement",
        "insta360-rs-data-underwater-model-a",
        "insta360-rs-data-underwater-model-b",
        "insta360-rs-data-underwater-resources",
    ):
        matches = [
            path for path, bundle in data_manifests if bundle["bundle_id"] == name
        ]
        require(len(matches) == 1, f"Source distribution must contain {name}")
        dependency = matches[0].parent
        for filename in ("Cargo.toml", "src/lib.rs", "LICENSE.md", "NOTICE.md"):
            require(
                (dependency / filename).is_file(),
                f"Source distribution lacks {name}/{filename}",
            )
        payload_roots.append(dependency / "assets")
    original_parts = {}
    for descriptor in json.loads(manifest.read_text(encoding="utf-8"))["assets"]:
        payloads = [
            directory / descriptor["path"]
            for directory in payload_roots
            if (directory / descriptor["path"]).is_file()
        ]
        require(
            len(payloads) == 1 and payloads[0].is_file(),
            f"Source distribution must contain exactly one {descriptor['path']}",
        )
        payload = payloads[0].read_bytes()
        require(
            len(payload) == descriptor["byte_length"],
            f"Source distribution changed the size of {descriptor['path']}",
        )
        require(
            hashlib.sha256(payload).hexdigest() == descriptor["sha256"],
            f"Source distribution changed {descriptor['path']}",
        )
        provenance = descriptor["provenance"]
        normalization = provenance["normalization"]
        if normalization == "identity":
            require(
                descriptor["sha256"] == provenance["source_sha256"],
                "Original asset source hash changed",
            )
        else:
            match = re.fullmatch(
                r"byte-preserving slice \[(\d+), (\d+)\); concatenate part0 then part1 to reconstruct original",
                normalization,
            )
            require(match is not None, "Unrecognized asset normalization")
            start, end = map(int, match.groups())
            require(
                end - start == len(payload),
                "Asset chunk size disagrees with its declared range",
            )
            key = (provenance["source_path"], provenance["source_sha256"])
            original_parts.setdefault(key, []).append((start, end, payload))
    verify_original_parts(original_parts)
    # Also compare asset descriptors and implementation with this checkout.
    # Building the archive proves all transitive include_bytes! paths resolve.
    asset_root = manifest.parent
    original = PACKAGE.parent / "src-rust" / "assets"
    if original.exists():
        for source in original.rglob("*"):
            if source.is_file() and source.name not in {".DS_Store", ".gitattributes"}:
                packaged = asset_root / source.relative_to(original)
                require(packaged.is_file(), f"Source distribution lacks {source.name}")
                require(
                    hashlib.sha256(packaged.read_bytes()).digest()
                    == hashlib.sha256(source.read_bytes()).digest(),
                    f"Source distribution changed {source.name}",
                )
    return root


def verify_original_parts(groups):
    """Reconstruct original vendor identities from strictly contiguous byte slices."""
    for (_, expected_hash), parts in groups.items():
        digest = hashlib.sha256()
        end = 0
        for start, next_end, payload in sorted(parts):
            require(
                start == end and next_end - start == len(payload),
                "Asset chunks overlap, have a gap, or have an invalid length",
            )
            digest.update(payload)
            end = next_end
        require(
            digest.hexdigest() == expected_hash, "Reassembled vendor asset hash changed"
        )


def install_wheel(wheel, environment, interpreter):
    """Install the exact wheel into a fresh, locked environment for one CPython."""
    # uv can otherwise default to a free-threaded build for these minors.
    selector = interpreter + "+gil" if interpreter in ("3.14", "3.15") else interpreter
    run(
        "uv",
        "sync",
        "--project",
        PACKAGE,
        "--locked",
        "--only-group",
        "wheel-test",
        "--python",
        selector,
        env={**os.environ, "UV_PROJECT_ENVIRONMENT": str(environment)},
    )
    python = environment / ("Scripts/python.exe" if os.name == "nt" else "bin/python")
    # installer unpacks arbitrary wheels. Require a resolver to accept the tags.
    run(
        "uv",
        "pip",
        "install",
        "--dry-run",
        "--no-index",
        "--no-deps",
        "--python",
        python,
        wheel,
    )
    run(python, "-I", "-m", "installer", wheel)
    return python


def test_installation(wheel, directory, tests, interpreters):
    for interpreter in interpreters:
        python = install_wheel(wheel, directory / f"venv-{interpreter}", interpreter)
        # The isolated runner checks the resolved extension path, GIL state
        # and linked HEVC encoder before exercising the API.
        run(
            python,
            "-I",
            "-X",
            "faulthandler",
            tests.parent / "scripts" / "run-tests.py",
            "--expected-python",
            interpreter,
            *(
                ["--require-recordings"]
                if "INSTA360_RS_RECORDINGS_DIR" in os.environ
                else []
            ),
            cwd=directory,
            timeout=300,
        )


def main():
    current = f"{sys.version_info.major}.{sys.version_info.minor}"
    if sysconfig.get_config_var("Py_GIL_DISABLED"):
        current += "t"
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--python",
        action="append",
        dest="interpreters",
        type=lambda value: value.removeprefix("python"),
        choices=TEST_PYTHONS,
        help="CPython minor to test (repeat for a matrix), defaulting to this Python",
    )
    args = parser.parse_args()
    interpreters = args.interpreters or [current]
    if not args.interpreters and current not in TEST_PYTHONS:
        parser.error("Select a supported interpreter with --python")
    for command in ["cargo", "ffmpeg", "ffprobe"]:
        require(
            shutil.which(command),
            f"{command} is required for complete build/FFI validation",
        )
    # Keep compilation reusable without retaining source archives or environments.
    env = os.environ.copy()
    env.setdefault("CARGO_TARGET_DIR", str(PACKAGE.parent / "target" / "python-tests"))
    # Each PEP 517 environment supplies its own Python to Maturin.
    env.pop("PYO3_PYTHON", None)
    with tempfile.TemporaryDirectory(prefix="insta360-python-build-") as temporary:
        root = Path(temporary)
        artifacts = root / "artifacts"
        package = stage_source(PACKAGE.parent, root / "checkout")
        # Check both PEP 517 builds in isolation, including the unpacked sdist.
        # The generated constraints live only for this invocation.
        constraints = root / "build-constraints.txt"
        run(
            "uv",
            "export",
            "--project",
            PACKAGE,
            "--locked",
            "--only-group",
            "wheel",
            "--output-file",
            constraints,
            "--quiet",
        )
        build = [
            "uv",
            "build",
            "--build-constraints",
            constraints,
            "--require-hashes",
        ]
        run(
            *build,
            "--python",
            "3.11",
            "--sdist",
            "--out-dir",
            artifacts,
            package,
            env=env,
        )
        (sdist,) = artifacts.glob("*.tar.gz")
        source = check_sdist(sdist, root / "source")
        # Run rebuilt wheels against the tests shipped in that same archive.
        source_tests = next(source.rglob("test_public_api.py")).parent
        # Standard 3.15 accepts both wheels. Always exercise them independently.
        standard = [p for p in interpreters if p != "3.15t"]
        dual = [p for p in interpreters if p in ("3.15", "3.15t")]
        for abi, targets in [(BASELINE_ABI, standard), (DUAL_ABI, dual)]:
            if not targets:
                continue
            for kind, project, tests in [
                ("direct", package, package / "tests"),
                ("rebuilt", source, source_tests),
            ]:
                directory = artifacts / kind / abi
                run(
                    *build,
                    "--python",
                    BUILD_PYTHONS[abi],
                    "--wheel",
                    "--out-dir",
                    directory,
                    project,
                    env=env,
                )
                (wheel,) = directory.glob("*.whl")
                check_wheel(wheel, abi)
                test_installation(wheel, directory, tests, targets)
    print(
        "Source archive, direct and rebuilt wheels, and isolated native API suites passed."
    )


if __name__ == "__main__":
    main()
