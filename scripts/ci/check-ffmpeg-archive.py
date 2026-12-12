"""Verify the FFmpeg SDK archive against the platform build before uploading it."""

import argparse
import hashlib
import re
import tarfile
from pathlib import Path


TARGETS = ("linux-x86_64", "macos-arm64", "windows-x86_64")


def check_sdk(prefix, downloads, target):
    notices = prefix / "share/insta360-rs"
    if not (notices / "complete").is_file():
        raise ValueError(f"Incomplete FFmpeg installation at {prefix}")
    for path in ("include/libavcodec/avcodec.h", "lib/pkgconfig/libavcodec.pc"):
        if not (prefix / path).stat().st_size:
            raise ValueError(f"Empty SDK file: {path}")

    sources = (notices / "SOURCES.txt").read_text(encoding="utf-8")
    recorded = re.findall(
        r"^(\w+) source: \S+/([^/\s]+)\nSHA-256: ([a-f0-9]{64})$", sources, re.MULTILINE
    )
    required = {"FFmpeg", "x265"}
    if target == "windows-x86_64":
        required.add("zlib")
    if {name for name, _, _ in recorded} != required:
        raise ValueError(f"Expected source notices for {sorted(required)}")
    for name, filename, digest in recorded:
        with (downloads / filename).open("rb") as source:
            if hashlib.file_digest(source, "sha256").hexdigest() != digest:
                raise ValueError(f"Incorrect {name} source checksum for {filename}")

    config = (notices / "BUILD-CONFIGURATION.txt").read_text(encoding="utf-8").splitlines()
    if target == "windows-x86_64":
        option = "--toolchain=msvc"
        for source, alias in (("z.lib", "zlib.lib"), ("libx265.lib", "x265.lib")):
            original = (prefix / "lib" / source).read_bytes()
            if not original or (prefix / "lib" / alias).read_bytes() != original:
                raise ValueError(f"Incorrect MSVC import library: {alias}")
        libraries = list((prefix / "bin").glob("avcodec-*.dll"))
    elif target == "macos-arm64":
        option = "--install-name-dir=@rpath"
        libraries = [prefix / "lib/libavcodec.dylib"]
    else:
        option = "--enable-shared"
        libraries = [prefix / "lib/libavcodec.so"]
    if option not in config or len(libraries) != 1 or not libraries[0].stat().st_size:
        raise ValueError(f"Missing {target} FFmpeg configuration or shared library")


def check_archive(root, target):
    cache = root / ".cache" / ("wheel" if target == "linux-x86_64" else "wheel-native")
    marker = cache / "sdk-prefix.txt"
    prefix = cache / marker.read_text(encoding="utf-8").strip()
    downloads = cache / "downloads"
    check_sdk(prefix, downloads, target)

    expected = {
        path.relative_to(root).as_posix(): path
        for path in (marker, prefix, *prefix.rglob("*"), downloads, *downloads.rglob("*"))
    }
    with tarfile.open(root / "dist/ffmpeg-sdk.tar.gz", "r|gz") as archive:
        for member in archive:
            path = expected.pop(member.name, None)
            if path is None:
                raise ValueError(f"Unexpected or duplicate archive member: {member.name}")
            if path.is_symlink():
                matches = member.issym() and member.linkname == path.readlink().as_posix()
            elif path.is_dir():
                matches = member.isdir()
            else:
                matches = member.isfile() and member.size == path.stat().st_size
                if matches:
                    with archive.extractfile(member) as packed, path.open("rb") as built:
                        packed_digest = hashlib.file_digest(packed, "sha256").digest()
                        matches = packed_digest == hashlib.file_digest(built, "sha256").digest()
            if not matches:
                raise ValueError(f"Archive differs from the build: {member.name}")
    if expected:
        raise ValueError(f"Missing archive members: {', '.join(sorted(expected))}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", choices=TARGETS)
    target = parser.parse_args().target
    check_archive(Path.cwd(), target)
    print(f"Verified {target} FFmpeg SDK archive")
