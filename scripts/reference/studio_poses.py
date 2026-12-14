# /// script
# requires-python = ">=3.11"
# dependencies = ["unicorn==2.1.4"]
# ///
"""Query ARM64 pose caches from isolated rotations and from live filter 10 output."""

import argparse
import json
import math
import platform
from pathlib import Path

from studio_filters import orientation
from studio_motion import ARM64, DATA, WORKER, Machine, reg


def lookup(image, track, time, origin):
    m = Machine(image, [0x2BAD098, 0x3FF263C, 0x3FF3974], [0x4310DE0])
    poses, clocks, output = DATA + 0x1000, DATA + 0x2000, DATA + 0x3000
    capacity = len(track) + 1
    for offset, address in [(0x98, poses), (0xC0, clocks)]:
        m.put(DATA + offset, "4Q", address, capacity, len(track), origin)
    for i, (tick, xyzw) in enumerate(track):
        slot = (i + origin) % capacity
        m.put(poses + 32 * slot, "4d", *xyzw)
        m.put(clocks + 8 * slot, "d", tick)
    m.set_x(20, DATA)
    m.set_x(21, output)
    m.set_d(8, time)
    m.cpu.reg_write(reg.UC_ARM64_REG_SP, DATA + 0x8000)
    # Start after acquiring the lock. Only the two verified libSystem math
    # imports may leave the function. The single-threaded run stops before unlock.
    start = 0x2BAD098
    imports = {0x3FF263C: math.acos, 0x3FF3974: math.sin}
    for _ in range(5):
        stop = m.run(start, (0x2BAD3B0, *imports))
        if stop == 0x2BAD3B0:
            return {"at": time, "status": m.x(22), "xyzw_bits": m.get(output, "4Q")}
        m.set_d(0, imports[stop](m.d(0)))
        start = m.cpu.reg_read(reg.UC_ARM64_REG_LR)
    raise RuntimeError("unexpected math call count")


def query_ring(m, case):
    """Read filter 10's output directly. Do not copy, reorder or reconstruct poses."""
    output = DATA + 0x75000
    times, _, count, origin = m.get(DATA + 0xC0, "4Q")
    if count != case["count"] - 2 or origin:
        raise ValueError("unexpected full-rate clock")
    start = m.get(times, "d")[0]
    end = m.get(times + (count - 1) * 8, "d")[0]
    queries = []
    for fraction in [-0.01, 0, 0.001, 0.07, 0.25, 0.5, 0.628, 0.999, 1, 1.01]:
        time = start + (end - start) * fraction
        m.set_x(20, DATA)
        m.set_x(21, output)
        m.set_d(8, time)
        m.cpu.reg_write(reg.UC_ARM64_REG_SP, DATA + 0x4F0000)
        m.run(0x2BAD098, (0x2BAD3B0,), budget=2000)
        queries.append(
            {"at": time, "status": m.x(22), "xyzw_bits": m.get(output, "4Q")}
        )
    case["queries"] = queries


def main():
    from studio_motion import arm64_image

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("worker", type=Path)
    image = arm64_image(parser.parse_args().worker)
    base = (1, (0, 0, 0, 1))
    z = (2, (0, 0, 0.6, 0.8))
    inverse = (3, (-0.6, 0, 0, -0.8))
    opposite = (4, (0.6, 0, 0, 0.8))
    cases = []
    for track in [
        [base],
        [base, z],
        [base, z, inverse, opposite],
        [z, inverse, opposite],
    ]:
        times = [0, 1, 1.3, 1.9, 2, 2.25, 2.75, 3, 3.9, 4, 4.1]
        rows = [lookup(image, track, t, 0) for t in times]
        if rows != [lookup(image, track, t, len(track)) for t in times]:
            raise ValueError("wrapped lookup differs")
        cases.append({"track": track, "queries": rows})
    if (platform.system(), platform.machine()) != ("Darwin", "arm64"):
        parser.error("filter replay requires Apple Silicon libSystem")
    batches = [
        dict(
            orientation(
                image, count, bias, query_ring, rate=rate, signal=signal, gyro_type=gyro
            ),
            gyro_type=gyro,
        )
        for gyro in [0, 16, 17, 26, 28, 36, 145, 147, 152]
        for count, rate, bias, signal in [
            (37, 512, False, "spin"),
            (953, 512, True, "spin"),
            (735, 64, False, "spin"),
            (5461, 512, True, "held_out"),
        ]
    ]
    print(
        json.dumps(
            {
                "worker_sha256": WORKER,
                "arm64_sha256": ARM64,
                "cases": cases,
                "batches": batches,
            },
            indent=2,
            allow_nan=False,
        )
    )


if __name__ == "__main__":
    main()
