# /// script
# requires-python = ">=3.11"
# dependencies = ["unicorn==2.1.4"]
# ///
"""Emit per-row time grids by running Studio ARM64 getFlowMap in isolation."""

import argparse
import json
from pathlib import Path

from studio_motion import ARM64, DATA, WORKER, Machine, arm64_image, exposure


def readout(image, values):
    timing = exposure(image, *values)
    samples = DATA + 0x1000
    machine = Machine(image, [0x1500CFC, 0x1501214])
    machine.set_d(8, timing["sweep_ms"] * 0.001)
    machine.set_d(9, timing["center_ms"] * 0.001)
    machine.set_x(24, DATA)
    # Preallocated vector. The snippet includes the original length check.
    machine.put(DATA + 0x90, "3Q", samples, samples + 408, samples + 408)
    machine.run(0x1500CFC, (0x1501214,))
    return {**timing, "seconds_bits": machine.get(samples, "51Q")}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("worker", type=Path)
    image = arm64_image(parser.parse_args().worker)
    results = {
        "worker_sha256": WORKER,
        "arm64_sha256": ARM64,
        "routine": "0x1500cfc..0x1501214",
        "development": [readout(image, (1000, 1.2, 0.004, 20, 10))],
        "held_out": [
            readout(image, values)
            for values in (
                (2001.25, -0.7, 1 / 30, 21.244, 10),
                (2000, 1.2, 0.004, 20, 6),
                (1000, 0.0, 0.002, 19.52, 10),
                (2, 0.0, 0.0039, 21.244001388549805, 10),
                (4294967296, 0.07, 0.01, 0.5, 10),
            )
        ],
    }
    print(json.dumps(results, indent=2, allow_nan=False))


if __name__ == "__main__":
    main()
