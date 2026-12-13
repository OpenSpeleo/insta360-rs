"""Fetch the recording corpus from Git LFS and verify the checked-out revision."""

import hashlib
import json
import os
import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
FIXTURES = ROOT / "tests" / "fixtures"
RECORDINGS = FIXTURES / "recordings"


def catalog_files(entries):
    """Keep camera qualification separate from chapter and lens-file identity."""
    layouts = entries["layouts"]
    profiles = {profile["id"]: profile for profile in entries["recordings"]}
    if (
        not profiles
        or len(profiles) != len(entries["recordings"])
        or set(profiles)
        != {key for key, value in layouts.items() if not value.get("layout_only")}
    ):
        raise ValueError("The layout and recording qualification IDs disagree")
    files = {}
    names = set()
    for key, layout in layouts.items():
        chapters = layout["chapters"]
        if (
            not re.fullmatch(r"[a-z0-9]+(?:-[a-z0-9]+)*", key)
            or not 1 <= len(chapters) <= 4096
        ):
            raise ValueError(f"Invalid recording layout {key}")
        if key in profiles and (len(chapters) != 1 or len(chapters[0]) != 1):
            raise ValueError(
                f"{key} has single-original references for a multi-file layout"
            )
        for chapter in chapters:
            if not 1 <= len(chapter) <= 2:
                raise ValueError(f"Invalid number of simultaneous inputs for {key}")
            for original in chapter:
                name = original["name"]
                if (
                    not re.fullmatch(r"[a-zA-Z0-9_-]+[.][iI][nN][sS][vV]", name)
                    or name.lower() in names
                ):
                    raise ValueError(f"Invalid or reused original filename for {key}")
                names.add(name.lower())
                path = (RECORDINGS / name).relative_to(ROOT).as_posix()
                files[path] = key
    return files, profiles


def main():
    entries = json.loads((FIXTURES / "recordings.json").read_text(encoding="utf-8"))
    files, profiles = catalog_files(entries)
    tracked = subprocess.check_output(
        [
            "git",
            "ls-tree",
            "-rz",
            "--name-only",
            "HEAD",
            "--",
            "tests/fixtures/recordings/",
        ],
        cwd=ROOT,
    )
    media = {p for p in tracked.decode().split("\0") if p.lower().endswith(".insv")}
    if media != set(files):
        raise ValueError(
            f"Catalog and committed recordings disagree: {sorted(media ^ set(files))}"
        )
    pointers = {
        item["name"]: item
        for item in json.loads(
            subprocess.check_output(
                ["git", "lfs", "ls-files", "--json", "HEAD"], cwd=ROOT
            )
        )["files"]
    }
    for path in files:
        if pointers.get(path, {}).get("oid_type") != "sha256":
            raise ValueError(f"{path} lacks a committed SHA-256 LFS pointer")
    verified = {"INSTA360_RS_RECORDINGS_DIR": str(RECORDINGS)}
    if subprocess.run(
        ["git", "config", "--get", "filter.lfs.clean"],
        cwd=ROOT,
        stdout=subprocess.DEVNULL,
        check=False,
    ).returncode:
        subprocess.run(
            ["git", "lfs", "install", "--local", "--skip-repo"], cwd=ROOT, check=True
        )
    subprocess.run(
        ["git", "lfs", "pull", "--include=" + ",".join(files), "--exclude=", "origin"],
        cwd=ROOT,
        check=True,
    )
    for path, name in files.items():
        expected, size = pointers[path]["oid"], pointers[path]["size"]
        recording = ROOT / path
        if recording.is_symlink() or not recording.is_file():
            raise ValueError(f"{path} must be a regular file")
        if name in profiles and profiles[name]["size"] != size:
            raise ValueError(f"{path} size differs from its catalog observations")
        digest = hashlib.sha256()
        with recording.open("rb") as source:
            for chunk in iter(lambda: source.read(1024 * 1024), b""):
                digest.update(chunk)
        if recording.stat().st_size != size or digest.hexdigest() != expected:
            raise ValueError(f"{path} does not match its committed Git LFS pointer")
        if name in profiles:
            variable = f"INSTA360_RS_{name.upper().replace('-', '_')}_SAMPLE"
            verified[variable] = str(recording)
        print(f"Verified {path} ({size} bytes)")
    if destination := os.environ.get("GITHUB_ENV"):
        with open(destination, "a", encoding="utf-8") as env:
            for variable, value in verified.items():
                print(f"{variable}={value}", file=env)


if __name__ == "__main__":
    main()
