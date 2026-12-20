# /// script
# requires-python = ">=3.11"
# dependencies = ["unicorn==2.1.4"]
# ///
"""Compare Studio 6.0.6 dual mounts and initial V6 projection with cases.json."""

import argparse
import ctypes
import hashlib
import json
import math
import platform
import struct
from pathlib import Path

from studio_motion import DATA, RETURN, Machine, reg, uc
from studio_projection import (
    BIND,
    FLOW,
    IDENTITY,
    LENS,
    MOUNT,
    PIXEL,
    PROJECTION,
    STACK,
    SinCos,
)

WORKER = "7bc69e4c3ddd9a3353a2da55cbeadd2ad12c4259fce279a44e4e9138e07828d2"
ARM64 = "f19c398815ebaa1a62c896660d9c1381c4ee9e191badb3adfa651e4f0d54c7d2"
CASES = Path(__file__).resolve().parents[2] / "tests/studio_projection/cases.json"
ASYMMETRIC = ((1.25, -0.75, 89.375), (2.375, 0.3125, 90.875))
TOKENS = DATA + 0x7000
SINCOS, ATOF, ATOI = 0x3BE77CC, 0x3BE7BC8, 0x3BE7BD4


def arm64_image(worker):
    with worker.open("rb") as source:
        if hashlib.file_digest(source, "sha256").hexdigest() != WORKER:
            raise ValueError("expected the pinned Studio 6.0.6 worker")
        source.seek(129236992)
        image = source.read(117921872)
    if hashlib.sha256(image).hexdigest() != ARM64:
        raise ValueError("unexpected ARM64 slice")
    return image


def machine(image, fields):
    m = Machine(
        image,
        [
            *range(0x2E86000, 0x2E8C000, 4096),
            SINCOS,
            0x1819904,
            0x3CED34,
            0x180F424,
            0x181F2AC,
            0x2E9A3EC,
        ],
        [0x436E000, 0x436F000, 0x3F00000, 0x3FAF000, 0x3FB9000, 0x48C0000, 0x4A4C508],
    )
    m.cpu.reg_write(reg.UC_ARM64_REG_SP, STACK)
    m.cpu.reg_write(reg.UC_ARM64_REG_FP, STACK + 0x250)
    # Stack guard indirection in the V1 path, and libc++ short strings.
    m.put(0x48C0870, "Q", DATA + 0x5F00)
    end = TOKENS + 24 * len(fields)
    m.put(STACK + 0x138, "QQ", TOKENS, end)
    for index, value in enumerate(fields):
        token = str(value).encode("ascii")
        if len(token) >= 23:
            raise ValueError("expected short offset token")
        m.put(TOKENS + index * 24, "23sB", token, len(token))

    system = ctypes.CDLL(None)
    trig = system.__sincos_stret
    trig.argtypes, trig.restype = [ctypes.c_double], SinCos
    system.atof.argtypes, system.atof.restype = [ctypes.c_char_p], ctypes.c_double
    system.atoi.argtypes, system.atoi.restype = [ctypes.c_char_p], ctypes.c_int

    def imported(cpu, address, _size, _context):
        if address == SINCOS:
            pair = trig(m.d(0))
            m.set_d(0, pair.sine)
            m.set_d(1, pair.cosine)
        else:
            if not TOKENS <= m.x(0) < end or (m.x(0) - TOKENS) % 24:
                raise ValueError("unexpected numeric conversion input")
            token = bytes(cpu.mem_read(m.x(0), 23))
            if address == ATOF:
                m.set_d(0, system.atof(token))
            else:
                m.set_x(0, system.atoi(token))
        cpu.reg_write(reg.UC_ARM64_REG_PC, cpu.reg_read(reg.UC_ARM64_REG_LR))

    for address in (SINCOS, ATOF, ATOI):
        m.cpu.hook_add(uc.UC_HOOK_CODE, imported, begin=address, end=address)
    return m


def mounts(image, version, angles):
    # Controlled fields from the dual offsets in tests/calibration.rs.
    coefficients = {
        1: (),
        2: (1, -0.1, 0.01, -0.001),
        3: (0.1, -0.01, 0.001, -0.0001, 0.00001),
        6: tuple(i / 100 for i in range(1, 14)),
    }[version]
    fields = [2]
    for cx, triple in zip((50, 150), angles, strict=True):
        fields.extend([40] if version <= 2 else [2, 55, 55.5])
        fields.extend([cx, 50, *triple])
        if version != 1:
            fields.extend([0, 0, 0, *coefficients, 200, 100, 113])
    fields.extend(
        [200, 100, 0x400 | 113] if version == 1 else [(version << 16) | 0x400]
    )

    # Enter OffsetParser after splitting the string. Preallocate both records.
    m = machine(image, fields)
    m.put(DATA, "QQ", LENS, 2)
    m.set_x(28, DATA)
    capacity = 4 if version == 1 else len(coefficients)
    for index in range(2):
        m.put(LENS + index * 0xC0, "QQ", DATA + 0x6000 + index * 0x100, capacity)
    m.run(0x2E86098, (0x2E8887C,), budget=8000)
    if m.x(19):
        raise ValueError(f"worker rejected V{version} offset")
    result = []
    for index in range(2):
        # MultiFlowstateSystem::init reads the matrix from the chosen record.
        m.set_x(25, DATA)
        m.set_x(22, index)
        m.set_x(24, 0xC0)
        m.set_d(10, 0)
        m.run(0x1819904, (0x1819984,))
        result.append(m.get(STACK + 0x50, "4d"))
    return m, result


def compose(m, mount, pose, target):
    m.put(MOUNT, "4d", *mount)
    m.put(FLOW, "4d", *target)
    m.put(STACK + 0x40, "4d", *pose)
    m.set_x(21, MOUNT)
    m.set_x(22, FLOW)
    m.run(0x180F424, (0x180F4C4,))
    return m.get(STACK + 0x20, "4d")


def configure_projection(m, case, distortion):
    # Rebase the original Project method and use the generator's controlled inputs.
    if m.get(0x4A4C530, "Q")[0] != 0x10000000000000 | 0x2E9A3EC:
        raise ValueError("unexpected Project rebase")
    m.put(0x4A4C530, "Q", 0x2E9A3EC)
    m.put(BIND + 8, "Q", DATA)
    m.put(DATA, "QQ", 0x4A4C508, PROJECTION)
    m.put(BIND + 0x18, "3d", 0, math.tau / 360, math.pi / 180)
    m.put(BIND + 0x40, "2d", *(1 / size for size in case["size"]))
    m.put(PROJECTION, "15d", case["cx"], 128, *distortion)
    m.put(PROJECTION + 0x90, "2d", 100, 102)
    m.put(PROJECTION + 0xB0, "3d", 1, math.cos(math.radians(100)), 1)


def project(m, xy, supplied=None):
    m.put(PIXEL, "2d", *xy)
    for index, address in enumerate((BIND, PIXEL, STACK + 0x20, PIXEL + 0x20)):
        m.set_x(index, address)
    m.cpu.reg_write(reg.UC_ARM64_REG_LR, RETURN)
    m.run(0x181F2AC, (0x181F330,))
    if supplied is not None:
        for register, value in zip((1, 0, 9), supplied, strict=True):
            m.set_d(register, value)
    sphere = (m.d(1), m.d(0), m.d(9))
    m.run(0x181F330, (0x181F3A4,))
    ray = m.get(STACK - 0x70, "3d")
    m.run(0x181F3A4)
    return sphere, ray, bool(m.x(0)), m.get(PIXEL + 0x20, "2d")


def check(label, actual, expected):
    fmt = f"<{len(expected)}d"
    if struct.pack(fmt, *actual) != struct.pack(fmt, *expected):
        raise ValueError(f"{label} mismatch {actual} vs {expected}")


def checked_mounts(image, angles):
    m, v6 = mounts(image, 6, angles)
    for version in (1, 2, 3):
        _, pair = mounts(image, version, angles)
        for slot in range(2):
            check(f"V{version} slot {slot} {angles}", pair[slot], v6[slot])
    return m, v6


def compare(image, references):
    cases = references["cases"] + references["held_out"] + references["bounds"]
    samples = visible = 0
    for number, case in enumerate(cases):
        slot = case["lens"]
        angles = [(-2, 3, 88)] * 2
        angles[slot] = case["angles"]
        m, pair = checked_mounts(image, angles)
        check(f"case {number} V6 mount", pair[slot], case["mount_xyzw"])
        # Only V6 projection is covered by the reference vectors.
        rotation = compose(m, pair[slot], case["pose_xyzw"], case["target_xyzw"])
        check(f"case {number} rotation", rotation, case["rotation_xyzw"])
        configure_projection(m, case, references["distortion"])
        for sample in case["samples"]:
            sphere, ray, valid, uv = project(m, sample["xy"])
            label = f"case {number} at {sample['xy']}"
            check(f"{label} sphere", sphere, sample["sphere"])
            check(f"{label} ray", ray, sample["ray"])
            if valid != sample["valid"]:
                raise ValueError(f"{label} visibility mismatch")
            if valid:
                check(f"{label} UV", uv, sample["uv"])
                visible += 1
            samples += 1
    if (len(cases), samples, visible) != (16, 128, 90):
        raise ValueError("unexpected projection coverage")
    print(
        "Matched 16 mounts per V1/V2/V3/V6, 128 initial V6 rays and visibility, 90 valid UVs"
    )

    # With identity poses, Studio +Y and -Z give the two projector test rays.
    m, pair = checked_mounts(image, ASYMMETRIC)
    configure_projection(m, cases[0], references["distortion"])
    for slot, mount in enumerate(pair):
        compose(m, mount, IDENTITY, IDENTITY)
        for axis, sphere in (("+Y", (0, 1, 0)), ("+Z", (0, 0, -1))):
            ray = project(m, (0, 0), supplied=sphere)[1]
            print(f"Slot {slot} projector {axis} -> {list(ray)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("worker", type=Path)
    args = parser.parse_args()
    if platform.system() != "Darwin" or platform.machine() != "arm64":
        raise RuntimeError("comparison needs Apple Silicon Darwin math")
    compare(arm64_image(args.worker), json.loads(CASES.read_text()))


if __name__ == "__main__":
    main()
