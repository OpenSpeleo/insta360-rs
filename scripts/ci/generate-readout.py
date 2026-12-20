# /// script
# requires-python = ">=3.13,<3.14"
# dependencies = ["numpy==2.5.5", "opencv-python-headless==5.1.0.95", "scipy==1.18.1"]
# ///
"""Measure X4 and X6 motion and sensor readout from the original LFS recordings."""

import argparse
import hashlib
import json
import struct
import subprocess
from itertools import combinations
from pathlib import Path

import cv2
import numpy as np
from scipy.spatial.transform import Rotation, Slerp

ROOT = Path(__file__).resolve().parents[2]
SOURCE_HASHES = {
    "x4": "3a13319af0c2e51e8ac2ceea10464a55ac07daa38aad2a1fee5f84fc97892b49",
    "x6": "c60c610d214dc728ea0206a190b0bf6c94bd2302e403fe7750ebae99d620c572",
}
# Preserve the original held-out captures across calibration changes. Each
# pair spans three frames. See docs/stabilization.md and tests/reference.
READOUT_STARTS = {
    "x4": [65, 74, 119, 132, 315, 334, 338, 356, 402, 424, 441, 508],
    "x6": [19, 49, 69, 79, 89, 99, 109, 159, 239, 249, 259, 269, 289, 299, 309],
}
MOTION_STARTS = {
    "x4": [119, 132, 315, 334, 338, 356, 402, 424],
    "x6": [8, 98, 108, 208, 218, 238, 278, 308],
}
# Original vertical-edge measurements on frame zero in calibrated lens order.
X6_EDGES = [
    [
        [[447, 271], [441, 369]],
        [[434, 238], [433, 355]],
        [[242, 269], [247, 358]],
        [[166, 200], [169, 383]],
    ],
    [
        [[502, 336], [518, 500]],
        [[580, 287], [594, 539]],
        [[370, 421], [366, 451]],
    ],
]


def source_measurements(path, camera):
    """Read indexed raw records at independently measured offsets in these exact files."""
    with path.open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != SOURCE_HASHES[camera]:
            raise ValueError(f"Expected the original {camera.upper()} LFS recording")

        def record(offset, size):
            stream.seek(offset)
            return stream.read(size)

        def read_double(offset):
            return struct.unpack("<d", record(offset, 8))[0]

        # Metadata tags 111 (current V6), 25 (sweep) and 28 (IMU adjustment).
        # Tag 29 enables the adjustment in both files.
        if camera == "x4":
            v6 = record(115_787_739, 521)
            sweep = read_double(115_786_123) * 1000
            adjustment = read_double(115_786_209) * 1000
            imu = record(114_163_712, 376_640)
            # Frame zero matches exposure row 6. Both lenses share this clock.
            exposure = record(114_032_640 + 6 * 16, 558 * 16)
            exposures = [exposure, exposure]
        else:
            v6 = record(136_208_814, 523)
            sweep = read_double(136_208_575) * 1000
            adjustment = read_double(136_208_661) * 1000
            imu = record(134_742_016, 237_620)
            # Native tracks 1 then 0 use exposure records 12 then 4.
            exposures = [record(133_562_368, 5184), record(134_610_944, 5184)]
    lenses = np.array(v6.decode().split("_")[1:-1], float).reshape(2, 27)
    centers = []
    for exposure in exposures:
        edges = np.array(list(struct.iter_unpack("<qd", exposure)))
        centers.append(edges[:, 0] - edges[:, 1] * 500_000 + adjustment)
    gyro = np.array(list(struct.iter_unpack("<q6H", imu)), float)
    times = gyro[:, 0]
    rates = (gyro[:, [5, 6, 4]] - 32768) / 32768 * 2000 * np.pi / 180
    return lenses, centers, sweep, trajectory(times, rates)


def trajectory(times, rates):
    """Integrate measured rates on the continuous native camera clock."""
    increments = Rotation.from_rotvec(
        (rates[:-1] + rates[1:]) * 0.5 * np.diff(times)[:, None] / 1e6
    )
    pose = Rotation.identity()
    orientations = [pose.as_quat()]
    for delta in increments:
        pose = pose * delta
        orientations.append(pose.as_quat())
    return Slerp(times, Rotation.from_quat(orientations))


def decode_pairs(path, starts, size):
    """Strict software decode in presentation order. Retain only measured pairs."""
    ordinals = sorted({frame for n in starts for frame in (n, n + 3)})
    select = "+".join(f"eq(n\\,{n})" for n in ordinals)
    videos = []
    # Both files have identity track transforms and reversed track order.
    for track in (1, 0):
        cmd = [
            "ffmpeg",
            "-loglevel",
            "error",
            "-xerror",
            "-err_detect",
            "explode",
            "-i",
            str(path),
            "-map",
            f"0:v:{track}",
            "-vf",
            f"select={select},scale={size}:{size}",
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            "gray",
            "-f",
            "rawvideo",
            "-",
        ]
        frames = np.frombuffer(subprocess.check_output(cmd), dtype=np.uint8)
        videos.append(dict(zip(ordinals, frames.reshape(len(ordinals), size, size))))
    return videos


def matches(first, last):
    size = len(first)
    if size == 720:
        count, distance, window, limit = 650, 8, (21, 21), 0.7
    else:
        count, distance, window, limit = 1300, 14, (31, 31), 0.8
    mask = np.zeros(first.shape, np.uint8)
    cv2.circle(mask, (size // 2, size // 2), 275 * size // 720, 255, -1)
    a = cv2.goodFeaturesToTrack(first, count, 0.012, distance, mask=mask)
    b, forward, _ = cv2.calcOpticalFlowPyrLK(first, last, a, None, winSize=window)
    again, backward, _ = cv2.calcOpticalFlowPyrLK(last, first, b, None, winSize=window)
    good = (forward * backward).ravel().astype(bool) & (
        np.linalg.norm(a - again, axis=2).ravel() < limit
    )
    return a[good, 0], b[good, 0]


def body_rays(pixels, lens, slot, camera, size):
    """Independently invert the recorded 13-term V6 distortion and unified camera."""
    xi, fx, fy, cx, cy, a, b, c = lens[:8]
    k1, k2, k3, k4, k5, p1, p2, p3, p4, s1, s2, s3, s4 = lens[11:24]
    # Tag 27 defines each centered crop. Preserve the coordinate conventions
    # of the original measurements (direct scaling on X4, pixel centers on X6).
    width, height = lens[24] / 2, lens[25]
    crop, center = (5760, 0) if camera == "x4" else (7680, 0.5)
    sensor = (pixels.astype(float) + center) * crop / size - center
    sensor += [(width - crop) / 2 + width * slot, (height - crop) / 2]
    target = (sensor - [cx, cy]) / [fx, fy]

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
    discriminant = 1 + (1 - xi * xi) * r2
    if np.any(discriminant < 0):
        raise ValueError(f"Feature outside the unified camera domain in lens {slot}")
    z = (xi + np.sqrt(discriminant)) / (1 + r2)
    native = np.column_stack((xy * z[:, None], z - xi))
    # Intrinsic YZX gives Ry(b+90) Rz(a) Rx(c). The slot-0 half-turn
    # around Z followed by the projector half-turn around Y reduces to Rx(pi).
    offset = Rotation.from_euler("YZX", [b + 90, a, c], degrees=True)
    projector = Rotation.from_euler("x" if slot == 0 else "y", 180, degrees=True)
    return (offset * projector).inv().apply(native)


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
    # An eigenvector and its negative define the same epipolar plane.
    return baseline if baseline[np.argmax(np.abs(baseline))] > 0 else -baseline


def lens_reference(frames, first, lens, slot, camera, centers, trajectory, sweep_us):
    size = len(frames[0])
    pixels = matches(*frames)
    rays = [body_rays(points, lens, slot, camera, size) for points in pixels]
    rows = [(points[:, 1] + 0.5) / size for points in pixels]
    training = slice(None, None, 2)
    withheld = np.arange(len(rows[0]))[1::2]
    if len(withheld) < 96:
        raise ValueError(
            f"Insufficient withheld features at frame {first} in lens {slot}"
        )
    indices = withheld[np.linspace(0, len(withheld) - 1, 96, dtype=int)]
    result = bytearray()
    scores = []
    for sweep, shift in (
        (0, 0),
        (sweep_us, 0),
        (-sweep_us, 0),
        (sweep_us, -sweep_us / 2),
        (sweep_us, sweep_us / 2),
    ):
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


def optical_rotations(videos, lenses, camera, starts):
    """Fit image rotations independently of the IMU trajectory."""
    observations = []
    for ordinal in starts:
        pairs = [[], []]
        for slot, video in enumerate(videos):
            pixels = matches(video[ordinal], video[ordinal + 3])
            for index, points in enumerate(pixels):
                pairs[index].append(body_rays(points, lenses[slot], slot, camera, 720))
        first, last = [np.concatenate(values) for values in pairs]
        mask = np.ones(len(first), bool)
        for _ in range(8 if camera == "x4" else 5):
            rotation, _ = Rotation.align_vectors(first[mask], last[mask])
            errors = np.linalg.norm(first - rotation.apply(last), axis=1)
            median = np.median(errors)
            if camera == "x4":
                mask = errors < max(0.002, median * 2)
            else:
                mask = errors < min(0.02, max(0.0012, median * 2.5))
        observations.append(
            {
                "frames": [ordinal, ordinal + 3],
                "optical_rotation_rad": rotation.as_rotvec().round(8).tolist(),
                "inliers": int(mask.sum()),
            }
        )
    return observations


def optical_motion(videos, lenses, camera):
    reference = {
        "method": (
            "Forward/backward tracked features from both original fisheyes, "
            "unprojected through the recorded V6 offset and crop. Joint robust "
            "rotations fit later rays to earlier rays without gyro input. "
            "Frame pairs are fixed across calibration changes."
        ),
        "observations": optical_rotations(
            videos, lenses, camera, MOTION_STARTS[camera]
        ),
    }
    if camera == "x6":
        endpoints = []
        for slot, edges in enumerate(X6_EDGES):
            points = np.array(edges).reshape(-1, 2)
            endpoints.extend(body_rays(points, lenses[slot], slot, camera, 720))
        top, bottom = np.array(endpoints).reshape(-1, 2, 3).transpose(1, 0, 2)
        normals = np.cross(top, bottom)
        normals /= np.linalg.norm(normals, axis=1)[:, None]
        up = np.linalg.svd(normals, full_matrices=False).Vh[-1]
        if (top - bottom).mean(axis=0) @ up < 0:
            up = -up
        reference["first_frame_up"] = up.round(8).tolist()
        reference["vertical_edges_top_to_bottom"] = {
            "coordinates": "pixel centers on 720 × 720 versions of the two physical fisheyes in frame zero",
            "physical_lens_0": X6_EDGES[0],
            "physical_lens_1": X6_EDGES[1],
        }
    return reference


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("camera", choices=SOURCE_HASHES)
    parser.add_argument("--source", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--motion-output", type=Path)
    args = parser.parse_args()
    camera = args.camera
    path = args.source or ROOT / f"tests/fixtures/recordings/insta360-{camera}.insv"
    paths = [path, args.output]
    if args.motion_output is not None:
        paths.append(args.motion_output)
    for a, b in combinations(paths, 2):
        if a.resolve() == b.resolve() or (a.exists() and b.exists() and a.samefile(b)):
            parser.error("the recording and each output must be distinct files")
    lenses, centers, sweep, poses = source_measurements(path, camera)
    starts = READOUT_STARTS[camera]
    videos = decode_pairs(path, starts, 720 if camera == "x4" else 1440)
    output = bytearray()
    scores = [[], []]
    for ordinal in starts:
        output.extend(struct.pack("<H", ordinal))
        for slot, video in enumerate(videos):
            frames = (video[ordinal], video[ordinal + 3])
            data, score = lens_reference(
                frames, ordinal, lenses[slot], slot, camera, centers[slot], poses, sweep
            )
            output.extend(data)
            scores[slot].append(score)
    args.output.write_bytes(output)
    if args.motion_output is not None:
        if camera == "x6":
            videos = decode_pairs(path, MOTION_STARTS[camera], 720)
        args.motion_output.write_text(
            json.dumps(optical_motion(videos, lenses, camera), indent=2) + "\n",
            encoding="utf-8",
        )
    print("Start ordinals", starts)
    for slot, values in enumerate(scores):
        print(f"Lens {slot} median relative residuals", np.median(values, axis=0))


if __name__ == "__main__":
    main()
