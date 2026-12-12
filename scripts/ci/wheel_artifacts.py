"""Validate exact wheel inventories for platform builds and publication."""

import argparse
import runpy
import tarfile
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PACKAGE_TESTS = runpy.run_path(str(ROOT / "src-python/scripts/test.py"))
ABIS = tuple(PACKAGE_TESTS["BUILD_PYTHONS"])
PLATFORMS = ("manylinux_2_28_x86_64", "macosx_11_0_arm64", "win_amd64")


def verify_wheels(directory, platforms, *, release=False):
    with (ROOT / "Cargo.toml").open("rb") as manifest:
        version = tomllib.load(manifest)["workspace"]["package"]["version"]
    expected = {
        directory / f"insta360_rs-{version}-{abi}-{platform}.whl": abi
        for platform in platforms for abi in ABIS
    }
    files = set(expected)
    if release:
        sdist = directory / f"insta360_rs-{version}.tar.gz"
        files.add(sdist)
    found = set(directory.iterdir() if release else directory.glob("*.whl"))
    if files != found:
        raise RuntimeError(f"Missing distributions: {files - found}, unexpected: {found - files}")
    if release:
        with tarfile.open(sdist, "r:gz") as archive:
            PACKAGE_TESTS["check_sdist_metadata"](archive, version)
    for wheel, abi in expected.items():
        PACKAGE_TESTS["check_wheel"](wheel, abi)
    return expected


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    verify_wheels(parser.parse_args().directory, PLATFORMS, release=True)
