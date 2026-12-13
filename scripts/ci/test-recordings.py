"""Run the LFS Rust contracts for a feature lane and require their success."""

import argparse
import json
import os
import re
import subprocess
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("lane", choices=("core", "shipping", "cli"))
    lane = parser.parse_args().lane
    root = Path(__file__).resolve().parents[2]
    directory = root / "tests/fixtures/recordings"
    entries = json.loads(directory.with_suffix(".json").read_text(encoding="utf-8"))[
        "recordings"
    ]
    required = {"lfs_recording_inventory", "lfs_recording_layouts"}
    features = ["--no-default-features"]
    active = ["core"]
    if lane != "core":
        required.update(
            {
                "lfs_packet_archive_and_native_lens_pairs",
                "lfs_image_accessory_detection",
                "lfs_ten_bit_video_export_preserves_native_precision_when_available",
                "lfs_enhancements_render_adjacent_native_pairs_and_reset_for_stills",
                "lfs_dropping_an_active_export_removes_its_published_images",
            }
        )
        features = (
            ["--all-features"]
            if lane == "cli"
            else ["--features", os.environ["SDK_LIBRARY_FEATURES"]]
        )
        active.append("media")
    if lane == "cli":
        required.add("lfs_recording_cli")
    for row in entries:
        for boundary in active:
            required.update(row.get("reference_tests", {}).get(boundary, []))
    command = [
        "cargo",
        "test",
        "--locked",
        *features,
        "--lib",
        "--tests",
        "lfs_",
        "--",
        "--ignored",
        "--test-threads=1",
    ]
    env = os.environ.copy()
    env.setdefault("INSTA360_RS_RECORDINGS_DIR", str(directory))
    with subprocess.Popen(
        command,
        cwd=root,
        env=env,
        stdout=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
    ) as process:
        for line in process.stdout:
            print(line, end="", flush=True)
            match = re.fullmatch(r"test (?:\w+::)*(\w+) \.\.\. ok\n", line)
            if match:
                required.discard(match[1])
    if process.returncode:
        raise SystemExit(process.returncode)
    if required:
        raise SystemExit(
            f"Missing passing recording contracts: {', '.join(sorted(required))}"
        )


if __name__ == "__main__":
    main()
