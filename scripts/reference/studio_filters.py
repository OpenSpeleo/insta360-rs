# /// script
# requires-python = ">=3.11"
# dependencies = ["unicorn==2.1.4"]
# ///
"""Replay the ARM64 worker's gyro and gravity stages on Apple Silicon.

Run with uv next to studio_motion.py. The full-rate vectors start before jitter
rejection. The long-window vectors supply cumulative gravity in X25.
See docs/studio-reference.md.
"""

import argparse
import ctypes
import hashlib
import json
import math
import os
import platform
import struct
from pathlib import Path

import unicorn as uc
from studio_motion import ARM64, DATA, RETURN, WORKER, Machine, arm64_image
from unicorn import arm64_const as reg


class SinCos(ctypes.Structure):
    _fields_ = [("sin", ctypes.c_double), ("cos", ctypes.c_double)]


def filter_machine(image):
    # C++ containers, Eigen, the box stage, filter code and imported trampolines.
    code = [
        0x18000,
        0x418000,
        0x640000,
        0x11DD000,
        0x1066000,
        0x1498000,
        0x1499000,
        0x149A000,
        0x149E000,
        0x149F000,
        0x14A2000,
        0x14A3000,
        0x2B7C000,
        0x2B9F000,
        0x2B94000,
        0x2BA2000,
        0x2BA3000,
        0x2BA6000,
        0x2BA7000,
        0x2BAC000,
        0x2BAD000,
        0x2BC3000,
        0x2BC4000,
        0x2BA8000,
        0x2BAA000,
        0x2BBA000,
        0x2BBB000,
        0x2BBC000,
        0x2BDA000,
        0x2BDB000,
        0x2BE5000,
        *range(0x2BCC000, 0x2BD0000, 4096),
        *range(0x2C1F000, 0x2C2A000, 4096),
        0x3FF1000,
        0x3FF2000,
        0x3FF3000,
    ]
    tables = [
        0x4309000,
        0x430A000,
        0x430E000,
        0x4308000,
        0x4310000,
        0x43D7000,
        0x4484000,
        0x44E0000,
        0x45C1000,
        0x44E4000,
        0x4775000,
        0x4776000,
        0x4779000,
        0x4EA0000,
        0x4EA7000,
    ]
    m = Machine(image, code, tables, size=0x500000, cpu_model=reg.UC_CPU_ARM64_MAX)

    # Relocate __stack_chk_guard, ___chkstk_darwin and Eigen's cache state.
    # The latter is initialized by the loads/stores at 0x14a31c4..0x14a31d4.
    m.put(0x4EA7F88, "Q", DATA + 0x1800)
    m.cpu.mem_write(DATA + 0x1800, os.urandom(8))
    m.put(0x4EA7E88, "Q", 0x3FF1000)
    m.put(0x4EA0F58, "Q", DATA + 0x1828)
    m.put(0x4EA7520, "Q", DATA + 0x1810)
    m.put(
        DATA + 0x1810, "QQQQ", *struct.unpack_from("<QQ", image, 0x448ED00), 0x80000, 1
    )

    # Resolve only the expected Darwin memory and math imports. Guest addresses
    # stay in Unicorn. No guest pointer is passed to a host library.
    sincos = ctypes.CDLL(None).__sincos_stret
    sincos.argtypes = [ctypes.c_double]
    sincos.restype = SinCos
    heap = DATA + 0x80000
    allocations = set()

    def imports(cpu, address, _size, _context):
        nonlocal heap
        x, y, z = (m.x(i) for i in range(3))
        if address in (0x3FF236C, 0x3FF31C4):  # operator new, malloc
            if x == 0 or heap + x > DATA + 0x400000:
                raise ValueError("guest allocation out of bounds")
            m.set_x(0, heap)
            allocations.add(heap)
            heap += (x + 15) & ~15
        elif address in (0x3FF2270, 0x3FF2C24):  # operator delete, free
            if x:
                allocations.remove(x)
        elif address == 0x3FF1000:
            if cpu.reg_read(reg.UC_ARM64_REG_SP) - m.x(9) < DATA + 0x400000:
                raise ValueError("guest stack exhausted")
        elif address == 0x3FF2864 and y <= 0x80000:  # bzero
            cpu.mem_write(x, bytes(y))
        elif address in (0x3FF323C, 0x3FF3248) and z <= 0x80000:  # memcpy, memmove
            cpu.mem_write(x, bytes(cpu.mem_read(y, z)))
        elif address == 0x3FF3260 and z <= 0x80000:  # memset_pattern16
            block = bytes(cpu.mem_read(y, 16))
            cpu.mem_write(x, (block * ((z + 15) // 16))[:z])
        elif address == 0x3FF24F8:
            pair = sincos(m.d(0))
            m.set_d(0, pair.sin)
            m.set_d(1, pair.cos)
        elif address == 0x3FF263C:
            m.set_d(0, math.acos(m.d(0)))
        elif address == 0x3FF2960:
            m.set_d(0, math.cos(m.d(0)))
        elif address == 0x3FF3974:
            m.set_d(0, math.sin(m.d(0)))
        elif address == 0x3FF34D0:
            m.set_d(0, math.pow(m.d(0), m.d(1)))
        else:
            raise ValueError(f"unexpected import or size at {address:#x}")
        cpu.reg_write(reg.UC_ARM64_REG_PC, cpu.reg_read(reg.UC_ARM64_REG_LR))

    m.cpu.hook_add(uc.UC_HOOK_CODE, imports, begin=0x3FF1000, end=0x3FF3FFF)
    return m


def signal(name, n):
    """Deterministic cumulative gravity vectors, before box differencing."""
    for i in range(n):
        if name == "upright":
            yield 0, 0, -i - 1
        elif name == "step":
            yield max(i - n // 2, 0), int(i >= n // 3), -i - 1
        elif name == "mixed":
            yield (19 * i) % 37 - 18, (i % 101) / 8, -i - 1 + (i % 5) / 16
        elif name == "zero":
            yield 1, -1, 0
        else:
            raise ValueError(name)


def capture(image, name, rate, count):
    m = filter_machine(image)
    stack = DATA + 0x4F0000
    m.cpu.reg_write(reg.UC_ARM64_REG_SP, stack)
    m.set_x(19, DATA)
    m.set_x(25, DATA + 0x10000)
    # Use constructor's ten-second window and the unskipped filter branch.
    m.put(DATA + 0x80, "dd", 1 / rate, 10.0)
    m.put(DATA + 0x248, "B", 0)
    rows = b"".join(struct.pack("<3d", *v) for v in signal(name, count))
    if len(rows) > 0x70000:
        raise ValueError("input overlaps guest heap")
    m.cpu.mem_write(m.x(25), rows)
    m.put(stack + 0x270, "Q", m.x(25) + len(rows))
    case = {
        "signal": name,
        "rate_hz": rate,
        "count": count,
        "input_sha256": hashlib.sha256(rows).hexdigest(),
    }
    if m.run(0x2BA759C, (0x2BA7A40, 0x2BA75D0), budget=2000000) == 0x2BA75D0:
        return {**case, "branch": "short"}
    if (m.x(0), m.d(0), m.d(1), m.x(3)) != (2, 1 / (1 / rate), 0.02, 0):
        raise ValueError("unexpected Butterworth arguments")
    denominator, numerator = m.x(1), m.x(2)
    m.run(0x2BA7A40, (0x2BA7B98,), budget=1000000)
    for key, ptr in (("a", denominator), ("b", numerator)):
        begin, end = m.get(ptr, "QQ")
        if end - begin != 24:
            raise ValueError("unexpected coefficient count")
        case[key] = m.get(begin, "3Q")
    matrix = m.x(2)
    if m.x(3) != matrix:
        raise ValueError("expected in-place filtering")
    m.run(0x2BA7B98, (0x2C25A04,), budget=2000000)
    sp = m.cpu.reg_read(reg.UC_ARM64_REG_SP)
    case["initial_state"] = m.get(m.get(sp + 0x38, "Q")[0], "2Q")
    m.run(0x2C25A04, (0x2BA7B9C,), budget=12000000)
    result, length = m.get(matrix, "QQ")
    if m.x(0) != 0 or length != count:
        raise ValueError("filter rejected input")
    case["first"] = m.get(result, "3Q")
    case["output_sha256"] = hashlib.sha256(
        m.cpu.mem_read(result, length * 24)
    ).hexdigest()
    return {**case, "branch": "long"}


def prefilters(image, rows):
    """Evaluate both filter objects from constructor state, retaining history."""
    m = filter_machine(image)
    jitter, fir = DATA, DATA + 0x100
    raw, cleaned, filtered = DATA + 0x200, DATA + 0x300, DATA + 0x400
    for ptr, constructor in [(jitter, 0x2BE51F8), (fir, 0x2BBADB4)]:
        m.set_x(0, ptr)
        m.cpu.reg_write(reg.UC_ARM64_REG_LR, RETURN)
        m.run(constructor, budget=10000)
    begin, end = m.get(fir, "QQ")
    if end - begin != 13 * 8:
        raise ValueError("unexpected default FIR width")
    coefficients = m.get(begin, "13Q")
    rejected = []
    jittered = bytearray()
    output = bytearray()
    for i, row in enumerate(rows):
        m.put(raw, "10d", *row)
        m.set_x(0, jitter)
        m.set_x(1, raw)
        m.set_x(2, cleaned)
        m.cpu.reg_write(reg.UC_ARM64_REG_LR, RETURN)
        m.run(0x2BE5218, budget=5000)
        if m.x(0) == 0:
            rejected.append(i)
            continue
        jittered.extend(m.cpu.mem_read(cleaned, 80))
        m.set_x(0, fir)
        m.set_x(1, cleaned)
        m.set_x(8, filtered)
        m.cpu.reg_write(reg.UC_ARM64_REG_LR, RETURN)
        m.run(0x2BDB018, budget=5000)
        output.extend(m.cpu.mem_read(filtered, 80))
    return {
        "coefficients": coefficients,
        "count": len(rows),
        "input_sha256": hashlib.sha256(
            b"".join(struct.pack("<10d", *row) for row in rows)
        ).hexdigest(),
        "without_output": rejected,
        "jitter_sha256": hashlib.sha256(jittered).hexdigest(),
        "fir_sha256": hashlib.sha256(output).hexdigest(),
    }


def gyro_rows(count):
    """Include an exactly-on-threshold spike and a larger three-axis excursion."""
    for i in range(count):
        omega = {1: (25, 25, 0), 6: (0, -36, 0), 24: (25, 25, 1)}.get(i, (0, 0, 0))
        yield [i / 16, (-1) ** i, i % 5, *omega, i % 3, i % 7, i / 4, i / 512]


def orientation(
    image, count, bias, on_corrected=None, *, rate=512, signal="spin", gyro_type=145
):
    """Replay the aligned batch loop with complete output rings and FIR disabled."""
    m = filter_machine(image)
    jitter, estimator = DATA + 0x1000, DATA + 0x2000
    m.set_x(0, jitter)
    m.run(0x2BE51F8, budget=10000)
    m.put(DATA + 0x30, "Q", jitter)
    if bias:
        m.set_x(0, estimator)
        m.set_x(1, 501)
        m.set_x(2, 50)
        m.cpu.reg_write(reg.UC_ARM64_REG_LR, RETURN)
        m.run(0x2BC3AF0, budget=10000)
        m.put(DATA + 0x368, "Q", estimator)
    rows = bytearray()
    for i in range(count):
        speed = (i % 7 - 3) / 256 if i < 620 else (i % 11 - 5) / 2
        motion = [1, i % 8 / 16, 1 / 4, speed, 1 / 512, 0]
        if signal == "held_out":
            motion = [-1, i % 9 / 8, -1 / 8, speed, (i % 5 - 2) / 16, (i % 17 - 8) / 4]
        elif signal == "zero_start" and i == 1:
            motion[:3] = [0, 0, 0]
        elif signal == "low_start":
            motion[0] = -1
            if i == 1:
                motion[:3] = [0.0, 0.0, 0.005]
        elif signal == "vertical":
            motion = [-1, 0, 0, 0, 0, 0]
        elif signal == "inverted":
            motion = [1, 0, 0, 0, 0, 0]
        rows.extend(struct.pack("<10d", *motion, 0, 0, 0, i / rate))
    base = DATA + 0x10000
    if len(rows) > 0x70000:
        raise ValueError("input overlaps heap")
    m.cpu.mem_write(base, bytes(rows))
    m.put(DATA + 0x400, "QQ", base, base + len(rows))
    m.put(DATA + 0x58, "I", gyro_type)
    m.put(DATA + 0x80, "dd", 1 / rate, 10.0)
    m.put(DATA + 0x124, "I", count)
    m.put(DATA + 0x338, "I", 1)
    # The normal file dispatcher selects the incremental correction (W4=0).
    m.put(DATA + 0x60, "I", 10)
    m.set_x(0, DATA)
    m.set_x(1, DATA + 0x400)
    m.run(0x2BA346C, (0x2BA6D40,))
    if (m.x(2), m.x(3), m.x(4)) != (1, 0, 0):
        raise ValueError("unexpected filter 10 options")
    # Use the worker prologue, bypass the two setup methods as in the
    # short batch, and supply the constructor objects and full output policy.
    stack = DATA + 0x4F0000
    m.cpu.reg_write(reg.UC_ARM64_REG_SP, stack + 0x5A0)
    m.run(0x2BA6D40, (0x2BA6DEC,))
    if m.get(DATA + 0x80, "d") != (1 / rate,):
        raise ValueError("unexpected mean interval")
    m.run(0x2BA6E18, (0x2BA759C,), budget=12000000)
    ring, capacity, n = m.get(DATA + 0x98, "QQQ")
    sums = m.get(stack + 0x268, "Q")[0]
    times = m.get(DATA + 0xC0, "Q")[0]
    if n != count - 2 or capacity != count:
        raise ValueError("incomplete orientation output")

    def digest(ptr, width):
        return hashlib.sha256(m.cpu.mem_read(ptr, n * width)).hexdigest()

    case = {
        "count": count,
        "bias": bias,
        "input_sha256": hashlib.sha256(rows).hexdigest(),
        "attitude_sha256": digest(ring, 32),
        "gravity_sha256": digest(sums, 24),
        "timestamp_sha256": digest(times, 8),
        "final_bias": m.get(estimator, "3Q"),
    }
    site = m.run(0x2BA759C, (0x2BA7BE4, 0x2BA7B9C), budget=16000000)
    if site == 0x2BA7BE4:
        case["short_sha256"] = digest(ring, 32)
    else:
        if m.x(0) != 0:
            raise ValueError("filter failed")
        values, length = m.get(stack + 0x198, "QQ")
        if length != n:
            raise ValueError("inconsistent filtered matrix")
        case.update(rate_hz=rate, signal=signal, filtered_sha256=digest(values, 24))
        branch = m.run(site, (0x2BA7FBC, 0x2BA81BC), budget=1000000)
        case["correction"] = "incremental" if branch == 0x2BA7FBC else "mean"
        m.run(branch, (0x2BA8410,), budget=7000000)
        case["long_sha256"] = digest(ring, 32)
        m.run(0x2BA8410, (0x2BA7BF0,), budget=1000)
        if m.x(19) != 0:
            raise ValueError("worker rejected correction")
    if on_corrected:
        on_corrected(m, case)
    return case


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("worker", type=Path)
    args = parser.parse_args()
    if (platform.system(), platform.machine()) != ("Darwin", "arm64"):
        parser.error("the reference uses Apple Silicon libSystem")
    image = arm64_image(args.worker)
    examples = [
        ("mixed", 0.244, 17),
        ("step", 1, 12),
        ("step", 1, 13),
        ("zero", 10, 109),
        ("upright", 100, 1012),
        ("mixed", 500, 5030),
    ]
    holdout = [
        ("mixed", 1.25, 29),
        ("step", 25, 333),
        ("mixed", 200, 2071),
        ("mixed", 1000, 10029),
    ]
    print(
        json.dumps(
            {
                "worker_sha256": WORKER,
                "arm64_sha256": ARM64,
                "prefilters": [
                    prefilters(image, list(gyro_rows(n))) for n in (18, 142)
                ],
                "orientations": [
                    orientation(image, n, b)
                    for n, b in [(5, False), (603, True), (2105, True), (729, False)]
                ],
                "long_orientations": [
                    orientation(image, n, b, rate=r, signal=p)
                    for n, b, r, p in [
                        (85, False, 8, "spin"),
                        (669, True, 64, "spin"),
                        (5341, True, 512, "held_out"),
                        (409, False, 32, "zero_start"),
                        (185, False, 16, "vertical"),
                        (85, False, 8, "inverted"),
                        (511, False, 32, "low_start"),
                    ]
                ],
                "development": [capture(image, *case) for case in examples],
                "held_out": [capture(image, *case) for case in holdout],
            },
            indent=2,
            allow_nan=False,
        )
    )
