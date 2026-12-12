"""Fetch selected Git LFS fixtures, verify them and export their paths for CI."""

import argparse
import hashlib
import os
import re
import subprocess
from pathlib import Path


def fixture(value):
    name, separator, relative = value.partition("=")
    path = Path(relative)
    if not (separator and re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", name)):
        raise argparse.ArgumentTypeError("use ENV_NAME=repo/relative/path")
    if (
        not relative
        or path.is_absolute()
        or ".." in path.parts
        or re.search(r"[\r\n,*?\[\]]", relative)
    ):
        raise argparse.ArgumentTypeError(
            "a repository-relative, literal Git LFS path is required"
        )
    return name, path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixtures", metavar="ENV_NAME=PATH", nargs="+", type=fixture)
    fixtures = parser.parse_args().fixtures
    paths = [p.as_posix() for _, p in fixtures]
    # Source-only checkouts can have the LFS binary on PATH without its Git
    # filters. In that case pull can exit successfully and leave a pointer.
    if subprocess.run(
        ["git", "config", "--get", "filter.lfs.clean"], stdout=subprocess.DEVNULL
    ).returncode:
        subprocess.run(["git", "lfs", "install", "--local", "--skip-repo"], check=True)
    subprocess.run(
        ["git", "lfs", "pull", "--include=" + ",".join(paths), "--exclude=", "origin"],
        check=True,
    )
    for name, path in fixtures:
        pointer = subprocess.check_output(["git", "show", f"HEAD:{path.as_posix()}"])
        fields = dict(
            line.split(" ", 1) for line in pointer.decode("ascii").splitlines()
        )
        digest = hashlib.sha256()
        with path.open("rb") as recording:
            for chunk in iter(lambda: recording.read(1024 * 1024), b""):
                digest.update(chunk)
        if (
            path.stat().st_size != int(fields["size"])
            or f"sha256:{digest.hexdigest()}" != fields["oid"]
        ):
            raise ValueError(f"{path} does not match its committed Git LFS pointer")
        if destination := os.environ.get("GITHUB_ENV"):
            with open(destination, "a", encoding="utf-8") as env:
                print(f"{name}={path.resolve()}", file=env)
        print(f"Verified {path} ({path.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
