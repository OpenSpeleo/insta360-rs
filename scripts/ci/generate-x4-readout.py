# /// script
# requires-python = ">=3.13,<3.14"
# dependencies = ["numpy==2.5.5", "opencv-python-headless==5.1.0.95", "scipy==1.18.1"]
# ///
"""Measure held-out X4 readout reference rays directly from the original LFS file."""

import argparse
import hashlib
import json
import re
import struct
import subprocess
from pathlib import Path

import cv2
import numpy as np
from scipy.spatial.transform import Rotation, Slerp

ROOT = Path(__file__).resolve().parents[2]
SOURCE_HASH = "3a13319af0c2e51e8ac2ceea10464a55ac07daa38aad2a1fee5f84fc97892b49"
# Full paired video, as (first ordinal, count).
WINDOWS = [(0, 558)]
SWEEP_US = 8956.889
HYPOTHESES = [
    (0, 0),
    (SWEEP_US, 0),
    (-SWEEP_US, 0),
    (SWEEP_US, -4478),
    (SWEEP_US, 4478),
]


def source_measurements(path):
    """Read indexed raw records at independently measured offsets in this exact file."""
    with path.open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != SOURCE_HASH:
            raise ValueError("Expected the original X4 LFS recording")

        def record(relative_offset, size):
            stream.seek(104_969_599 + relative_offset)
            return stream.read(size)

        metadata = record(10_816_175, 3014)
        offsets = re.findall(rb"2(?:_[-+\d.e]+){14,}", metadata)
        v6 = next(value for value in offsets if value.endswith(b"_394240"))
        lenses = np.array(v6.decode().split("_")[1:-1], float).reshape(2, 27)
        exposure = np.array(list(struct.iter_unpack("<qd", record(9_063_041, 9040))))
        gyro = np.array(
            list(struct.iter_unpack("<q6H", record(9_194_113, 376640))), float
        )
    # First frame camera timestamp equals exposure row 6. Tags 28 and 29 declare a +1.6 ms alignment correction.
    edges = exposure[6:564]
    frame_centers = edges[:, 0] - edges[:, 1] * 500_000 + 1600
    # All native observations form one continuous run.
    times = gyro[:, 0]
    rates = (gyro[:, 4:] - 32768) / 32768 * 2000 * np.pi / 180
    rates = rates[:, [1, 2, 0]]
    increments = Rotation.from_rotvec(
        (rates[:-1] + rates[1:]) * 0.5 * np.diff(times)[:, None] / 1e6
    )
    pose = Rotation.identity()
    orientations = [pose.as_quat()]
    for delta in increments:
        pose = pose * delta
        orientations.append(pose.as_quat())
    trajectory = Slerp(times, Rotation.from_quat(orientations))
    return lenses, frame_centers, times, rates, trajectory


def held_out_ordinals(centers, times, rates, eligible):
    """Choose disjoint intervals by angular acceleration before looking at any rays."""
    candidates = []
    for start, count in WINDOWS:
        for ordinal in range(start, start + count - 3):
            if ordinal not in eligible:
                continue
            first, last = np.searchsorted(times, centers[[ordinal, ordinal + 3]])
            candidates.append((np.linalg.norm(rates[first] - rates[last]), ordinal))
    chosen = []
    for _, ordinal in sorted(candidates, reverse=True):
        if all(abs(previous - ordinal) >= 3 for previous in chosen):
            chosen.append(ordinal)
        if len(chosen) == 12:
            break
    return sorted(chosen)


def decode_window(path, track, first, count):
    # Decode the independently selected encoded packet window in software.
    packets = subprocess.check_output(
        [
            "ffmpeg",
            "-loglevel",
            "error",
            "-ss",
            f"{first * 1001 / 30000:.6f}",
            "-i",
            str(path),
            "-map",
            f"0:v:{track}",
            "-c:v",
            "copy",
            "-frames:v",
            str(count),
            "-bsf:v",
            "hevc_mp4toannexb",
            "-f",
            "hevc",
            "-",
        ]
    )
    cmd = [
        "ffmpeg",
        "-loglevel",
        "error",
        "-xerror",
        "-err_detect",
        "explode",
        "-f",
        "hevc",
        "-i",
        "-",
        "-vf",
        "scale=720:720",
        "-pix_fmt",
        "gray",
        "-f",
        "rawvideo",
        "-",
    ]
    frames = np.frombuffer(subprocess.check_output(cmd, input=packets), dtype=np.uint8)
    return frames.reshape(count, 720, 720)


def matches(first, last):
    mask = np.zeros(first.shape, np.uint8)
    cv2.circle(mask, (360, 360), 275, 255, -1)
    a = cv2.goodFeaturesToTrack(first, 650, 0.012, 8, mask=mask)
    b, forward, _ = cv2.calcOpticalFlowPyrLK(first, last, a, None, winSize=(21, 21))
    again, backward, _ = cv2.calcOpticalFlowPyrLK(
        last, first, b, None, winSize=(21, 21)
    )
    good = (forward * backward).ravel().astype(bool) & (
        np.linalg.norm(a - again, axis=2).ravel() < 0.7
    )
    return a[good, 0], b[good, 0]


def body_rays(pixels, lens, slot):
    """Independently invert the recorded 13-term V6 distortion and unified camera."""
    xi, fx, fy, cx, cy, ex, ey, ez = lens[:8]
    k1, k2, k3, k4, k5, p1, p2, p3, p4, s1, s2, s3, s4 = lens[11:24]
    target = (pixels * 5760 / 720 - [cx - 8000 * slot - 1120, cy - 120]) / [fx, fy]

    def distort(xy):
        x, y = xy.T
        r2 = x * x + y * y
        r4 = r2 * r2
        radial = 1 + r2 * (k1 + r2 * (k2 + r2 * (k3 + r2 * (k4 + r2 * k5))))
        px, py = p1 + r2 * p3, p2 + r2 * p4
        return np.column_stack(
            (
                x * radial
                + px * (r2 + 2 * x * x)
                + 2 * py * (x * y)
                + s1 * r2
                + s3 * r4,
                y * radial
                + py * (r2 + 2 * y * y)
                + 2 * px * (x * y)
                + s2 * r2
                + s4 * r4,
            )
        )

    xy = target.copy()
    for _ in range(9):
        residual = distort(xy) - target
        jacobian = np.stack(
            [(distort(xy + d) - distort(xy)) / 1e-7 for d in np.eye(2) * 1e-7], axis=2
        )
        xy -= np.linalg.solve(jacobian, residual[..., None])[:, :, 0]
    r2 = (xy * xy).sum(1)
    z = (xi + np.sqrt(np.maximum(0, 1 + (1 - xi * xi) * r2))) / (1 + r2)
    native = np.column_stack((xy * z[:, None], z - xi))
    extrinsics = Rotation.from_euler("xyz", [ex, ey + 90, ez], degrees=True)
    if slot == 1:
        extrinsics = Rotation.from_euler("y", 180, degrees=True) * extrinsics
    return extrinsics.inv().apply(native)


def translation_baseline(normals, first_rays):
    """Fit translation on training correspondences only, for one timing hypothesis."""
    mask = np.ones(len(normals), bool)
    for _ in range(6):
        selected = normals[mask]
        _, axes = np.linalg.eigh(selected.T @ selected)
        baseline = axes[:, 0]
        scale = np.maximum(0.05, np.linalg.norm(np.cross(first_rays, baseline), axis=1))
        residuals = np.abs(normals @ baseline) / scale
        mask = residuals <= max(0.00025, np.median(residuals) * 2)
    return baseline


def lens_reference(frames, first, lens, slot, centers, trajectory):
    pixels = matches(*frames)
    rays = [body_rays(points, lens, slot) for points in pixels]
    rows = [(points[:, 1] + 0.5) / 720 for points in pixels]
    training = slice(None, None, 2)
    withheld = np.arange(len(rows[0]))[1::2]
    if len(withheld) < 96:
        raise ValueError(
            f"Insufficient withheld features at frame {first} in lens {slot}"
        )
    indices = withheld[np.linspace(0, len(withheld) - 1, 96, dtype=int)]
    result = bytearray()
    scores = []
    for sweep, shift in HYPOTHESES:
        poses = [
            trajectory(centers[ordinal] + shift + sweep * (row.astype(float) - 0.5))
            for ordinal, row in zip((first, first + 3), rows)
        ]
        delta = poses[0].inv() * poses[1]
        normals = np.cross(delta.apply(rays[1]), rays[0])
        baseline = translation_baseline(normals[training], rays[0][training])
        result.extend(baseline.astype("<f4").tobytes())
        scale = np.maximum(
            0.05, np.linalg.norm(np.cross(rays[0][indices], baseline), axis=1)
        )
        scores.append(np.median(np.abs(normals[indices] @ baseline) / scale))
    result.extend(
        np.column_stack([v[indices] for v in [*rays, *rows]]).astype("<f4").tobytes()
    )
    return result, np.array(scores) / scores[0]


def optical_rotations(videos, lenses, chosen):
    """Fit image rotations independently of the IMU trajectory."""
    observations = []
    for ordinal in [value for value in chosen if value >= 85][:8]:
        pairs = [[], []]
        for slot, video in enumerate(videos):
            pixels = matches(video[ordinal], video[ordinal + 3])
            for index, points in enumerate(pixels):
                pairs[index].append(body_rays(points, lenses[slot], slot))
        first, last = [np.concatenate(values) for values in pairs]
        mask = np.ones(len(first), bool)
        for _ in range(8):
            rotation, _ = Rotation.align_vectors(first[mask], last[mask])
            errors = np.linalg.norm(first - rotation.apply(last), axis=1)
            mask = errors < max(0.002, np.median(errors) * 2)
        observations.append(
            {
                "frames": [ordinal, ordinal + 3],
                "optical_rotation_rad": rotation.as_rotvec().tolist(),
                "inliers": int(mask.sum()),
            }
        )
    return {
        "method": "Independent robust Kabsch rotations from forward/backward tracked image features in both original fisheyes, inverted through the recorded V6 lens model and sensor crop. Selection uses only feature availability and angular-acceleration windows before image residuals are inspected; gyro is not used to fit image rotations.",
        "observations": observations,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--source",
        type=Path,
        default=ROOT / "tests/fixtures/recordings/insta360-x4.insv",
    )
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--motion-output", type=Path)
    args = parser.parse_args()
    lenses, centers, times, rates, trajectory = source_measurements(args.source)
    videos = [decode_window(args.source, track, 0, 558) for track in (1, 0)]
    eligible = {
        ordinal
        for ordinal in range(555)
        if all(len(matches(video[ordinal], video[ordinal + 3])[0]) >= 192 for video in videos)
    }
    chosen = held_out_ordinals(centers, times, rates, eligible)
    if len(chosen) != 12:
        raise ValueError(f"Need twelve feature-rich disjoint windows, found {len(chosen)}")
    output = bytearray()
    scores = [[], []]
    for start, count in WINDOWS:
        # Calibrated lens 0 is native second stream. Both track transforms are identity.
        for ordinal in (x for x in chosen if start <= x < start + count):
            output.extend(struct.pack("<H", ordinal))
            for slot, video in enumerate(videos):
                frames = (video[ordinal - start], video[ordinal - start + 3])
                data, score = lens_reference(
                    frames, ordinal, lenses[slot], slot, centers, trajectory
                )
                output.extend(data)
                scores[slot].append(score)
    args.output.write_bytes(output)
    if args.motion_output is not None:
        args.motion_output.write_text(
            json.dumps(optical_rotations(videos, lenses, chosen), indent=2) + "\n",
            encoding="utf-8",
        )
    print("Start ordinals", chosen)
    for slot, values in enumerate(scores):
        print(f"Lens {slot} median relative residuals", np.median(values, axis=0))


if __name__ == "__main__":
    main()
