"""Build both stable ABI wheels from one source distribution using the shared Cargo target."""

import argparse
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path


def unpack_sdist(archive_path, destination):
    def build_input(member, path):
        # Maturin normalizes archive mtimes for reproducible distributions.
        # Cargo checks workspace inputs against the cached build's timestamp.
        if not (member.isfile() or member.isdir()):
            raise ValueError(f"Unexpected sdist member: {member.name}")
        return tarfile.data_filter(member, path).replace(mtime=None)

    with tarfile.open(archive_path) as archive:
        archive.extractall(destination, filter=build_input)
    (root,) = destination.iterdir()
    return root.resolve()


def main():
    from wheel_artifacts import PACKAGE_TESTS

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    args, build_options = parser.parse_known_args()
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    maturin = [sys.executable, "-m", "maturin"]
    with tempfile.TemporaryDirectory() as temporary:
        staging = Path(temporary)
        subprocess.run([*maturin, "sdist", "--out", staging], check=True)
        (archive,) = staging.glob("*.tar.gz")
        project = unpack_sdist(archive, staging / "source")
        # With both PyO3 features enabled even standard 3.15 selects abi3t.
        # Each Maturin invocation must see just its own target interpreter.
        for abi, selector in PACKAGE_TESTS["BUILD_PYTHONS"].items():
            venv = staging / selector
            wheel_dir = staging / abi
            subprocess.run(["uv", "venv", "--python", selector, venv], check=True)
            python = venv / ("Scripts/python.exe" if os.name == "nt" else "bin/python")
            subprocess.run(
                [*maturin, "build", "--release", "--locked", "--out", wheel_dir,
                 "--interpreter", python, *build_options],
                cwd=project,
                env={**os.environ, "PYO3_PYTHON": str(python)},
                check=True,
            )
            # A previous wheel in dist must never satisfy a missing ABI build.
            (wheel,) = wheel_dir.glob("*.whl")
            PACKAGE_TESTS["check_wheel"](wheel, abi)
            shutil.move(wheel, out / wheel.name)
        shutil.copyfile(archive, out / archive.name)


if __name__ == "__main__":
    main()
