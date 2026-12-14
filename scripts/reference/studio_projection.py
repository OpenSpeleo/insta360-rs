# /// script
# requires-python = ">=3.11"
# dependencies = ["unicorn==2.1.4"]
# ///
"""Run isolated V6 offset, dual mount, flow rotation and CPU projection stages."""

import argparse
import ctypes
import json
import math
import platform
from pathlib import Path

import unicorn as uc
from studio_motion import ARM64, DATA, RETURN, WORKER, Machine, arm64_image
from unicorn import arm64_const as reg


class SinCos(ctypes.Structure):
    _fields_ = [("sine", ctypes.c_double), ("cosine", ctypes.c_double)]


def machine(image):
    m = Machine(
        image,
        [
            0x2B7F1D0,
            0x150BFE8,
            0x150C068,
            0x33CF90,
            0x33D00C,
            0x1500C30,
            0x1507C90,
            0x1511990,
            0x2B91C38,
            0x2B92030,
            0x3FF24F8,
            0x3FF3974,
        ],
        [0x4310DE0, 0x43BFE90, 0x5023F10, 0x4F19D58],
    )
    # Run the imported Darwin math routines on scalar inputs.
    sincos = ctypes.CDLL(None).__sincos_stret
    sincos.argtypes = [ctypes.c_double]
    sincos.restype = SinCos

    def system_sincos(cpu, _address, _size, _context):
        pair = sincos(m.d(0))
        m.set_d(0, pair.sine)
        m.set_d(1, pair.cosine)
        cpu.reg_write(reg.UC_ARM64_REG_PC, cpu.reg_read(reg.UC_ARM64_REG_LR))

    m.cpu.hook_add(uc.UC_HOOK_CODE, system_sincos, begin=0x3FF24F8, end=0x3FF24F8)

    def system_trig(cpu, address, _size, _context):
        m.set_d(0, (math.acos if address == 0x3FF263C else math.sin)(m.d(0)))
        cpu.reg_write(reg.UC_ARM64_REG_PC, cpu.reg_read(reg.UC_ARM64_REG_LR))

    for address in (0x3FF263C, 0x3FF3974):
        m.cpu.hook_add(uc.UC_HOOK_CODE, system_trig, begin=address, end=address)
    return m


STACK = DATA + 0x9000
LENS = DATA + 0x1000
MOUNT = DATA + 0x2000
FLOW = DATA + 0x3000
PROJECTION = DATA + 0x4000
BIND = DATA + 0x5000
PIXEL = DATA + 0x6000
IDENTITY = (0, 0, 0, 1)
# Intrinsics and clipping angle are controlled inputs to the projection stage.
DISTORTION = [
    0.01,
    -0.002,
    0.003,
    -0.0004,
    0.0005,
    0.0006,
    -0.0007,
    0.0008,
    -0.0009,
    0.001,
    -0.0011,
    0.0012,
    -0.0013,
]


def dual_mount(m, index, angles):
    m.cpu.reg_write(reg.UC_ARM64_REG_SP, STACK)
    m.run(0x2B7F1D0, (0x2B7F1F0,))
    # V6 angle fields immediately after atof and assignment of the CameraParams slot.
    base = LENS + index * 0xC0
    for register, value in enumerate(angles, 8):
        m.set_d(register, value)
    m.set_x(19, base + 0xB0)
    m.set_x(27, base + 0xB0)
    m.run(0x2B7F1F4, (0x2B7F3F4,))
    # MultiFlowstateSystem::init loads the matrix and calls Eigen's own conversion.
    m.put(DATA, "QQ", LENS, 2)
    m.set_x(25, DATA)
    m.set_x(22, index)
    m.set_x(24, 0xC0)
    m.set_d(10, 0)
    m.run(0x150BFE8, (0x150C068,))
    q = m.get(STACK + 0x50, "4d")
    m.put(MOUNT, "4d", *q)
    return q


def compose(m, pose, target):
    m.put(STACK + 0x40, "4d", *pose)
    m.put(FLOW, "4d", *target)
    m.set_x(21, MOUNT)
    m.set_x(22, FLOW)
    m.run(0x1500C30, (0x1500CD0,))
    # CPU worker at a readout table entry. No interpolation is required there.
    m.set_x(8, STACK + 0x40)
    m.set_x(20, MOUNT)
    m.set_x(26, FLOW)
    m.put(FLOW + 0x38, "Q", FLOW)
    m.run(0x1507C90, (0x1507D34,))
    if m.get(STACK + 0x20, "4Q") != m.get(STACK + 0x70, "4Q"):
        raise ValueError("initial and refined rotations disagree")
    return m.get(STACK + 0x20, "4d")


def project(m, xy, supplied=None):
    m.put(PIXEL, "2d", *xy)
    for reg_index, addr in enumerate([BIND, PIXEL, STACK + 0x20, PIXEL + 0x20]):
        m.set_x(reg_index, addr)
    m.cpu.reg_write(reg.UC_ARM64_REG_LR, RETURN)
    m.run(0x1511990, (0x1511A14,))
    if supplied is not None:
        for register, value in zip((1, 0, 9), supplied, strict=True):
            m.set_d(register, value)
    sphere = (m.d(1), m.d(0), m.d(9))
    m.run(0x1511A14, (0x1511A88,))
    ray = m.get(STACK - 0x70, "3d")
    m.run(0x1511A88)
    return {
        "xy": xy,
        "sphere": sphere,
        "ray": ray,
        "valid": bool(m.x(0)),
        "uv": m.get(PIXEL + 0x20, "2d"),
    }


def readout(m, samples, poses, vertical, size):
    # Rebase the original setPanoMappingFunction callback. Capture the normalized
    # coordinate path from getFlowMap and FlowMapCpu, limited to one output cell.
    slot = 0x4F19D58
    if m.get(slot, "Q")[0] != 0x10000000000000 | 0x1511990:
        raise ValueError("unexpected pano callback rebase")
    m.put(slot, "Q", 0x1511990)
    m.put(BIND, "Q", slot - 0x30)
    job, captures, out = DATA + 0x6600, DATA + 0x6800, DATA + 0x6A00
    renderer, table, args = DATA + 0x6C00, DATA + 0x7000, DATA + 0x7900
    m.put(job + 0x50, "Qii", captures, 0, 1)
    m.put(
        captures,
        "10Q",
        out,
        renderer,
        STACK + 0x20,
        args,
        args + 8,
        MOUNT,
        args + 24,
        FLOW,
        args + 32,
        args + 48,
    )
    m.put(out, "4Q", out + 32, 1, 1, 1)
    m.put(renderer + 0x38, "Q", BIND)
    m.put(renderer + 0xA8, "Q", table)
    m.put(renderer + 0x198, "B", 1)
    m.put(renderer + 0x1A0, "Q", PIXEL)
    m.put(args, "QddQ4d", vertical, 1.0, 1.0, renderer, *size, 0.0, 0.0)
    for i, q in enumerate(poses):
        m.put(table + i * 32, "4d", *q)

    def count_iteration(_cpu, _address, _size, _context):
        nonlocal iterations
        iterations += 1

    m.cpu.hook_add(uc.UC_HOOK_CODE, count_iteration, begin=0x1507D50, end=0x1507D50)
    for sample in samples:
        iterations = 0
        m.put(PIXEL, "2d", *sample["xy"])
        m.set_x(0, job)
        m.set_x(1, 1)
        m.set_x(2, 0)
        m.cpu.reg_write(reg.UC_ARM64_REG_LR, RETURN)
        m.run(0x1507A48, budget=30000)
        sample["iterations"] = iterations
        sample["readout_uv"] = m.get(out + 32, "2f")


def capture(
    image,
    angles,
    index,
    pose,
    target,
    poses,
    *,
    vertical=False,
    size=(256, 256),
    cx=128,
):
    m = machine(image)
    mount = dual_mount(m, index, angles)
    rotation = compose(m, pose, target)
    # Original RadtanDistortPro vtable with the Project slot rebased.
    slot = 0x5023F10 + 16 + 0x28
    if m.get(slot, "Q")[0] != 0x10000000000000 | 0x2B91C38:
        raise ValueError("unexpected Project rebase")
    m.put(slot, "Q", 0x2B91C38)
    m.put(BIND + 8, "Q", DATA)
    m.put(DATA, "QQ", 0x5023F10 + 16, PROJECTION)
    m.put(BIND + 0x18, "3d", 0, math.tau / 360, math.pi / 180)
    m.put(BIND + 0x40, "2d", 1 / size[0], 1 / size[1])
    m.put(PROJECTION, "15d", cx, 128, *DISTORTION)
    m.put(PROJECTION + 0x90, "2d", 100, 102)
    m.put(PROJECTION + 0xB0, "3d", 1, math.cos(math.radians(100)), 1)
    if poses is None:
        # Identity mount. Exercise the angular clip at adjacent binary64 depths.
        z = -0.1836481776669303
        return [
            project(m, (0, 0), (0.19817968016021803, 0.9628074372434029, depth))
            for depth in (z, math.nextafter(z, 0.0), math.nextafter(z, -1.0))
        ]
    samples = [
        project(m, xy)
        for xy in [
            (0, 90),
            (90, 90),
            (180, 90),
            (270, 90),
            (45, 0),
            (136, 180),
            (37, 53),
            (313, 123),
        ]
    ]
    readout(m, samples, poses, vertical, size)
    return {
        "vertical": vertical,
        "size": size,
        "cx": cx,
        "angles": angles,
        "lens": index,
        "mount_xyzw": mount,
        "pose_xyzw": pose,
        "target_xyzw": target,
        "rotation_xyzw": rotation,
        "samples": samples,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("worker", type=Path)
    if platform.system() != "Darwin" or platform.machine() != "arm64":
        raise RuntimeError("projection regeneration needs Apple Silicon Darwin sincos")
    image = arm64_image(parser.parse_args().worker)
    # Include antipodal representations, a constant segment and fast motion.
    poses = []
    for i in range(51):
        t = 0.06 * (max(i, 6) - 25)
        sign = 1 if i % 3 else -1
        poses.append(
            [sign * math.sin(t) * 0.6, 0, sign * math.sin(t) * 0.8, sign * math.cos(t)]
        )
    rows = [
        capture(image, angles, lens, pose, target, poses, vertical=bool(lens))
        for angles, pose, target in (
            ([0, 0, 90], IDENTITY, IDENTITY),
            ([1, 0, 90], IDENTITY, IDENTITY),
            ([0, 0, 91], IDENTITY, IDENTITY),
            ([1.25, -0.75, 89.375], (0.5, -0.5, 0.5, 0.5), (0, 0.6, 0, 0.8)),
        )
        for lens in range(2)
    ]
    held_out = [
        capture(image, angles, lens, pose, target, poses, vertical=bool(lens))
        for angles, pose, target in (
            ([2.375, 0.3125, 90.875], (0.6, 0, 0, 0.8), (0, -0.8, 0, 0.6)),
            ([-3, -1, -90.3], (0, 0, 0.8, 0.6), (-0.5, 0.5, 0.5, 0.5)),
            ([45, 120, 144], (0, 0.6, 0, 0.8), (0.8, 0, 0, 0.6)),
        )
        for lens in range(2)
    ]
    # Reverse the axis choice for each slot. A narrower canvas exercises
    # endpoint clamping and a non-power-of-two reciprocal in the callback.
    bounds = [
        capture(
            image,
            [1.25, -0.75, 89.375],
            lens,
            IDENTITY,
            IDENTITY,
            poses,
            vertical=not bool(lens),
            size=(191, 149),
            cx=30,
        )
        for lens in range(2)
    ]
    print(
        json.dumps(
            {
                "worker_sha256": WORKER,
                "arm64_sha256": ARM64,
                "distortion": DISTORTION,
                "poses_xyzw": poses,
                "cutoff": capture(image, [0, -90, 0], 1, IDENTITY, IDENTITY, None),
                "cases": rows,
                "held_out": held_out,
                "bounds": bounds,
            },
            indent=2,
            allow_nan=False,
        )
    )


if __name__ == "__main__":
    main()
