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


def main():
    entries = json.loads((FIXTURES / "recordings.json").read_text(encoding="utf-8"))
    names = [entry["id"] for entry in entries["recordings"]]
    if (
        not names
        or len(set(names)) != len(names)
        or any(not re.fullmatch(r"[a-z0-9]+(?:-[a-z0-9]+)*", name) for name in names)
    ):
        raise ValueError("The recording catalog must contain unique camera fixture IDs")
    files = [
        (RECORDINGS / f"insta360-{name}.insv").relative_to(ROOT).as_posix()
        for name in names
    ]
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
    for name, path in zip(names, files):
        expected, size = pointers[path]["oid"], pointers[path]["size"]
        recording = ROOT / path
        digest = hashlib.sha256()
        with recording.open("rb") as source:
            for chunk in iter(lambda: source.read(1024 * 1024), b""):
                digest.update(chunk)
        if recording.stat().st_size != size or digest.hexdigest() != expected:
            raise ValueError(f"{path} does not match its committed Git LFS pointer")
        verified[f"INSTA360_RS_{name.upper().replace('-', '_')}_SAMPLE"] = str(
            recording
        )
        print(f"Verified {path} ({size} bytes)")
    if destination := os.environ.get("GITHUB_ENV"):
        with open(destination, "a", encoding="utf-8") as env:
            for variable, value in verified.items():
                print(f"{variable}={value}", file=env)


if __name__ == "__main__":
    main()
