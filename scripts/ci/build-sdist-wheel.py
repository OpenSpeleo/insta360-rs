"""Build a wheel from its source distribution using the shared Cargo target."""

import argparse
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
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    args, build_options = parser.parse_known_args()
    out = args.out.resolve()
    maturin = [sys.executable, "-m", "maturin"]
    with tempfile.TemporaryDirectory() as temporary:
        staging = Path(temporary)
        subprocess.run([*maturin, "sdist", "--out", staging], check=True)
        (archive,) = staging.glob("*.tar.gz")
        project = unpack_sdist(archive, staging / "source")
        subprocess.run(
            [*maturin, "build", "--release", "--locked", "--out", out, *build_options],
            cwd=project,
            check=True,
        )
        shutil.copyfile(archive, out / archive.name)


if __name__ == "__main__":
    main()
