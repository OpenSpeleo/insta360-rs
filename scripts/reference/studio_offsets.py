# /// script
# requires-python = ">=3.11"
# dependencies = ["unicorn==2.1.4"]
# ///
"""Bounded Studio offset selector and AF input probes. See studio-reference.md."""

import argparse
import json
import struct
from itertools import product
from pathlib import Path

from studio_motion import ARM64, DATA, WORKER, Machine, arm64_image, reg

# Named ExtraMetadata::k*FieldNumber symbols in the ARM64 worker.
FIELDS = {
    "Offset": 0x45E576C,
    "OriginalOffset": 0x45E579C,
    "OffsetV2": 0x45E582C,
    "OffsetV3": 0x45E5830,
    "OriginalOffsetV2": 0x45E5834,
    "OriginalOffsetV3": 0x45E5838,
    "OffsetV6": 0x45E5914,
    "OriginalOffsetV6": 0x45E5918,
    "CaptureOffsetVersion": 0x45E5978,
    "AfLensInfo": 0x45E59F0,
    "LensAccessoryOffset": 0x45E5A18,
    "OffsetV8": 0x45E5A40,
    "OffsetInfo": 0x45E5A64,
}


def dual_v1(image, word):
    # Start after numeric conversion of the last token, then exercise
    # the two-lens branch and both field extractions on the same word.
    m = Machine(image, [0x2FE40FC, 0x2FE89B4])
    m.set_x(0, word)
    m.set_x(26, DATA)
    m.run(0x2FE4438, (0x2FE4448,))
    m.set_x(0, 2)
    m.run(0x2FE4668, (0x2FE4670,))
    for lens in range(2):
        m.set_x(0, word)
        m.set_x(19, lens)
        m.run(0x2FE46C8, (0x2FE46D0,))
    m.set_x(0, word)
    m.run(0x2FE4E48, (0x2FE89B8,))
    return {
        "word": word,
        "lens_ids": m.get(DATA, "2I"),
        "version": m.get(DATA + 0x1C, "I")[0],
    }


def selected_offset(image, primary, secondary):
    # Synthetic libc++ string fields in AssetInfo. Only presence, length,
    # and which pointer the selector chooses are measured, never validity.
    m = Machine(image, [0x14EA8D8])
    m.set_x(0, DATA)
    sources = {}
    for slot, length, name in [
        (0xF0, primary, "GetOffset"),
        (0x378, secondary, "GetOffsetV6"),
    ]:
        if length is None:
            continue
        m.put(DATA + slot + 24, "B", 1)
        if length < 23:
            m.put(DATA + slot + 23, "B", length)
            sources[DATA + slot] = name
        else:
            address = DATA + slot + 0x1000
            sources[address] = name
            m.put(DATA + slot, "3Q", address, length, (1 << 63) | 128)
            m.cpu.mem_write(address, b"x" * length)
    # Stop at the selected field copy, or empty string construction.
    pc = m.run(0x14EA8D8, (0x14EA92C, 0x14EA978, 0x14EA948))
    pointer = m.x(8) if pc == 0x14EA92C else m.x(1)
    return {
        "primary_length": primary,
        "secondary_length": secondary,
        "selected_slot": None if pc == 0x14EA948 else sources[pointer],
    }


def branch(image, start, first, second):
    # Measure each isolated conditional at the boolean input boundary.
    m = Machine(image, [start])
    m.cpu.reg_write(reg.UC_ARM64_REG_SP, DATA + 0x1000)
    return {
        "entry": hex(start),
        "false": hex(run_condition(m, start, first, second, 0)),
        "true": hex(run_condition(m, start, first, second, 1)),
    }


def run_condition(m, start, first, second, value):
    m.set_x(0, value)
    return m.run(start, (first, second))


def af_arguments(image, words, length):
    # Two contiguous arithmetic blocks on either side of the buffer release.
    m = Machine(image, [0x13D0918])
    m.set_x(21, DATA)
    m.set_x(22, length)
    m.cpu.reg_write(reg.UC_ARM64_REG_FP, DATA + 0x1000)
    m.put(DATA, "2i", *words)
    m.run(0x13D0918, (0x13D0944,))
    target = m.run(0x13D0948, (0x13D0964, 0x13D09D8))
    return {
        "buffer_i32": words,
        "byte_length": length,
        "input_af_offset_x2_x3": [m.x(2), m.x(3)] if target == 0x13D0964 else None,
    }


def references(image):
    return {
        "worker_sha256": WORKER,
        "arm64_sha256": ARM64,
        "fields": {
            name: struct.unpack_from("<I", image, addr)[0]
            for name, addr in FIELDS.items()
        },
        "dual_v1": [
            dual_v1(image, word)
            for word in (131, 387, 643, 1155, 142, 398, 654, 1166, 1095, 1137)
        ],
        "asset_info": [
            selected_offset(image, a, b)
            for a, b in product([None, 0, 1, 100], repeat=2)
        ],
        "predicates": {
            name: branch(image, *args)
            for name, args in {
                "primary_has_offset": (0x13CF6DC, 0x13CF72C, 0x13CF6EC),
                "primary_has_offset_v6": (0x13CF844, 0x13CF930, 0x13CF864),
                "primary_is_valid": (0x13CF938, 0x13CF950, 0x13CF93C),
                "extra_info_has_offset_v6": (0x13C77DC, 0x13C7878, 0x13C781C),
                "video_has_offset": (0x13FEDA4, 0x13FEE20, 0x13FEDC4),
                "video_has_offset_v6": (0x1405B50, 0x1405BCC, 0x1405B70),
                "secondary_has_offset_v8": (0x13D0630, 0x13D0B0C, 0x13D0650),
                "secondary_has_af_lens_info": (0x13D0840, 0x13D09D8, 0x13D0860),
                "generated_min_code": (0x13D097C, 0x13D0EF4, 0x13D0980),
                "generated_is_valid": (0x13D0988, 0x13D0EF4, 0x13D098C),
                "secondary_has_offset_v6": (0x13D0B9C, 0x13D0D34, 0x13D0BBC),
                "secondary_is_valid": (0x13D0D3C, 0x13D0D50, 0x13D0D40),
                "secondary_is_default": (0x13D0D4C, 0x13D0EC0, 0x13D0D50),
            }.items()
        },
        "af_inputs": [
            af_arguments(image, words, length)
            for words, length in [
                ((17, 42), 3),
                ((17, 42), 4),
                ((17, 42), 7),
                ((17, 42), 8),
                ((0, 0), 8),
                ((-1, 42), 8),
                ((17, -1), 8),
            ]
        ],
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("worker", type=Path)
    args = parser.parse_args()
    print(json.dumps(references(arm64_image(args.worker)), indent=2, allow_nan=False))
