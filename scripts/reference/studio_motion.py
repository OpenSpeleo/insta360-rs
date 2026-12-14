# /// script
# requires-python = ">=3.11"
# dependencies = ["unicorn==2.1.4"]
# ///
"""Extract motion references from a specific Studio release, entirely offline.

Only the original instruction/data pages are mapped. Unsupported paths, calls
outside these pages or exhausting the instruction budget abort extraction.
No Studio code executes on the host. See docs/studio-reference.md.
"""

import argparse
import hashlib
import json
import struct
from pathlib import Path

import unicorn as uc
from unicorn import arm64_const as reg

WORKER = "80618a484882cbb12b813c5af4214d310006ecd3556a50e58177be70456f4635"
ARM64 = "80d9a4bcf89852a403bbbe619ebede3643224aafe266f9bb2ab3cf549e82f58c"
DATA = 0x10000000
RETURN = 0x20000000


def arm64_image(worker: Path) -> bytes:
    """Check the universal file and ARM64 slice before using release-specific addresses."""
    with worker.open("rb") as source:
        if hashlib.file_digest(source, "sha256").hexdigest() != WORKER:
            raise ValueError("unrecognized Studio worker")
        # LC_FUNCTION_STARTS evidence identifies this slice in the pinned universal file.
        source.seek(139132928)
        image = source.read(125764880)
    if hashlib.sha256(image).hexdigest() != ARM64:
        raise ValueError("unexpected ARM64 slice")
    return image


class Machine:
    """Bounded ARM64 interpreter with separate read-only image and writable input."""

    def __init__(self, image, code, tables=(), size=0x10000, cpu_model=None):
        self.cpu = uc.Uc(uc.UC_ARCH_ARM64, uc.UC_MODE_ARM)
        if cpu_model is not None:
            self.cpu.ctl_set_cpu_model(cpu_model)
        for addresses, permissions in (
            (code, uc.UC_PROT_EXEC),
            (tables, uc.UC_PROT_READ),
        ):
            for page in {addr & ~4095 for addr in addresses}:
                if not 0 <= page < 0x50D8000:
                    raise ValueError("page outside file-backed TEXT and DATA_CONST")
                self.cpu.mem_map(page, 4096, uc.UC_PROT_READ | permissions)
                self.cpu.mem_write(page, image[page : page + 4096])
        self.cpu.mem_map(DATA, size, uc.UC_PROT_READ | uc.UC_PROT_WRITE)
        self.cpu.reg_write(reg.UC_ARM64_REG_SP, DATA + size)
        self.cpu.reg_write(reg.UC_ARM64_REG_LR, RETURN)

    def put(self, addr, fmt, *values):
        self.cpu.mem_write(addr, struct.pack("<" + fmt, *values))

    def get(self, addr, fmt):
        return struct.unpack(
            "<" + fmt, self.cpu.mem_read(addr, struct.calcsize("<" + fmt))
        )

    def set_x(self, index, value):
        self.cpu.reg_write(reg.UC_ARM64_REG_X0 + index, value)

    def x(self, index):
        return self.cpu.reg_read(reg.UC_ARM64_REG_X0 + index)

    def set_d(self, index, value):
        (bits,) = struct.unpack("<Q", struct.pack("<d", value))
        self.cpu.reg_write(reg.UC_ARM64_REG_D0 + index, bits)

    def d(self, index):
        bits = self.cpu.reg_read(reg.UC_ARM64_REG_D0 + index)
        return struct.unpack("<d", struct.pack("<Q", bits))[0]

    def run(self, start, stops=(RETURN,), budget=500):
        def stop(cpu, _addr, _size, _data):
            cpu.emu_stop()

        hooks = [
            self.cpu.hook_add(uc.UC_HOOK_CODE, stop, begin=addr, end=addr)
            for addr in stops[1:]
        ]
        try:
            self.cpu.emu_start(start, stops[0], count=budget)
            pc = self.cpu.reg_read(reg.UC_ARM64_REG_PC)
            if pc not in stops:
                raise RuntimeError(f"instruction budget reached at {pc:#x}")
            return pc
        finally:
            for hook in hooks:
                self.cpu.hook_del(hook)


CAMERAS = {
    "X4 Air": (0x4F142A8, [131, 140, 141, 142, 147, 148, 149, 150, 196]),
    "X4": (0x4F14288, [71, 86, 87, 106, 107, 108]),
    "X5": (0x4F142A0, [113, 114, 115, 117, 118, 119, 120, 156]),
    "X6": (0x4F142D8, [193, 197, 198, 199]),
    "X3": (0x4F14260, [70, 71, 76, 77, 78, 79, 84, 86, 87]),
    "ONE X2": (0x4F14238, [41, 42, 43, 44, 52]),
    "ONE X": (0x4F14218, [19, 24, 27, 29]),
    "ONE RS": (0x4F14250, [33, 38, 39, 40, 51, 59, 62]),
    "ONE R": (0x4F14230, [33, 38, 39, 40, 51, 59]),
    "ONE": (0x4F14200, [13, 17]),
}


def lens_versions(image):
    # Enter after converting the final offset token to an unsigned integer.
    m = Machine(image, [0x2FE89B0])
    m.set_x(26, DATA)
    for byte in range(256):
        word = (6 << 16) | (byte << 8)
        m.set_x(0, word)
        m.run(0x2FE89B0, (0x2FE89B8,))
        yield word, m.get(DATA + 0x1C, "I")[0]


def lens_configs(image):
    # Stop on entry to a diagnostic block, before its first logging call.
    diagnostics = (0x14E940C, 0x14E9184, 0x14E9258, 0x14E933C, 0x14E9CEC, 0x14E954C)
    m = Machine(image, [0x14E90C4], [0x45C2C00, 0x4F142A8])
    initial = m.cpu.context_save()
    versions = list(lens_versions(image))
    for family, (camera_slot, ids) in CAMERAS.items():
        groups = {}
        for lens in ids:
            accepted = []
            rejected = {}
            for word, version in versions:
                m.cpu.context_restore(initial)
                m.put(DATA + 0x10, "I", 0xFFFFFFFF)
                m.set_x(0, DATA)
                m.set_x(1, lens)
                m.set_x(2, version)
                m.set_x(3, m.get(camera_slot, "Q")[0])
                pc = m.run(0x14E90C4, (RETURN, *diagnostics))
                if pc == RETURN:
                    (gyro_type,) = m.get(DATA + 0x10, "I")
                    if m.x(0) != 1 or gyro_type == 0xFFFFFFFF:
                        raise RuntimeError("unexpected lens return")
                    accepted.append((word, version, gyro_type))
                else:
                    rejected[hex(pc)] = rejected.get(hex(pc), 0) + 1
            key = (tuple(accepted), tuple(rejected.items()))
            groups.setdefault(key, []).append(lens)
        for (allowed, diagnostic_counts), lenses in groups.items():
            # Some earlier lenses produce the same gyro type for every input.
            uniform = len(allowed) == 256 and len({entry[2] for entry in allowed}) == 1
            yield {
                "family": family,
                "all_versions_gyro_type": allowed[0][2] if uniform else None,
                "lens_ids": lenses,
                "accepted": []
                if uniform
                else [{"word": w, "version": v, "gyro_type": g} for w, v, g in allowed],
                "diagnostic_counts": dict(diagnostic_counts),
            }


def align_axes(image, gyro_type, acceleration, angular_velocity):
    m = Machine(image, [0x2B948FC], [0x4775756])
    m.put(DATA, "6d", *acceleration, *angular_velocity)
    m.set_x(0, DATA)
    m.set_x(1, gyro_type)
    m.run(0x2B948FC)
    values = m.get(DATA, "6d")
    return {
        "gyro_type": gyro_type,
        "acceleration": acceleration,
        "angular_velocity": angular_velocity,
        "aligned_gravity": values[:3],
        "aligned_rate": values[3:],
    }


def resolve_filter(image, camera_slot):
    # Actual VideoAsset getters, taking the no-extra-info path and the recorded
    # camera pointer. Rebase the two function pointers in the ARM64 vtable.
    table = 0x4F15FE8 + 16
    m = Machine(
        image,
        [0x14EB104, 0x140A7E4, 0x140AFF0, 0x140B004],
        [table + 0x120, camera_slot],
    )
    for offset, expected in ((0x120, 0x140A7E4), (0xB8, 0x140AFF0)):
        (entry,) = m.get(table + offset, "Q")
        if entry != 0x10000000000000 | expected:
            raise ValueError("unexpected chained rebase in VideoAsset")
        m.put(table + offset, "Q", expected)
    m.put(DATA, "Q", table)
    m.put(DATA + 0x130, "Q", m.get(camera_slot, "Q")[0])
    m.set_x(0, DATA)
    m.run(0x14EB104)
    return m.x(0)


def subtype_filter(image, default_filter, subtype):
    # IsStaticTimelapseVideo after SubMediaType, then ResolveFilterType's
    # final selection following IsStaticTimelapseVideo.
    m = Machine(image, [0x13D93A8, 0x14EB27C])
    m.set_x(0, subtype)
    m.run(0x13D93A8, (0x13D93B0,))
    m.set_x(20, default_filter)
    m.run(0x14EB27C, (0x14EB288,))
    return m.x(0)


def dispatch(image, filter_type, timestamps, prior_interval):
    # Stop at the actual filter entry. A return instead of a call is an error
    # code from inputGyroDataBatch's own validation.
    entries = {
        0x2BA361C: "WithFilter",
        0x2BA38B8: "OfflineVQF",
        0x2BA6D40: "WithBoxGravityFilter",
        0x2BA8534: "WithGravityFitting",
    }
    m = Machine(image, [0x2BA346C, *entries])
    vector = DATA + 0x400
    rows = vector + 0x100
    end = rows + 80 * len(timestamps)
    m.put(DATA + 0x60, "I", filter_type)
    m.put(DATA + 0x80, "d", prior_interval)
    m.put(vector, "3Q", rows, end, end)
    for index, time in enumerate(timestamps):
        m.put(rows + index * 80 + 0x48, "d", time)
    m.set_x(0, DATA)
    m.set_x(1, vector)
    target = m.run(0x2BA346C, (RETURN, *entries))
    return {
        "requested_filter": filter_type,
        "timestamps": timestamps,
        "prior_interval": prior_interval,
        "interval": m.get(DATA + 0x80, "d")[0],
        "selected_filter": m.get(DATA + 0x60, "I")[0],
        "target": entries.get(target),
        "error": struct.unpack("<i", struct.pack("<I", m.x(0)))[0]
        if target == RETURN
        else None,
    }


def exposure(image, exposure_ms, delay_ms, shutter_seconds, sweep_ms, filter_type):
    # Enter PrecomputeStabilization after its metadata reads. The special
    # camera predicate at +0x384 is false in these inputs.
    m = Machine(image, [0x1425254, 0x14CB7FC])
    m.set_d(8, delay_ms)
    m.set_d(9, sweep_ms)
    m.set_x(19, DATA)
    m.set_x(20, DATA + 0x500)
    m.cpu.reg_write(reg.UC_ARM64_REG_SP, DATA + 0x1000)
    m.put(DATA + 0x109C, "I", filter_type)
    site = m.run(0x1425254, (0x14252A8, 0x14252B8))
    effective_delay = center_ms = None
    if site == 0x14252A8:
        effective_delay = m.d(0)
        # StaticAddDeltaTime immediately after the shutter lookup.
        m.set_d(0, shutter_seconds)
        m.set_d(8, effective_delay)
        m.set_d(9, exposure_ms)
        m.run(0x14CB7FC, (0x14CB818,))
        center_ms = m.d(0)
        # Corresponding ConvertToGyroTimeMs block must agree bit for bit.
        m.set_d(0, shutter_seconds)
        m.set_d(8, effective_delay)
        m.set_d(9, exposure_ms)
        m.run(0x14CB77C, (0x14CB798,))
        if struct.pack("<d", m.d(0)) != struct.pack("<d", center_ms):
            raise ValueError("gyro time conversion paths disagree")
    return {
        "exposure_ms": exposure_ms,
        "delay_ms": delay_ms,
        "shutter_seconds": shutter_seconds,
        "sweep_ms": sweep_ms,
        "filter_type": filter_type,
        "effective_delay_ms": effective_delay,
        "center_ms": center_ms,
    }


def references(image):
    lenses = list(lens_configs(image))
    gyro_types = {row["gyro_type"] for family in lenses for row in family["accepted"]}
    gyro_types.update(
        row["all_versions_gyro_type"]
        for row in lenses
        if row["all_versions_gyro_type"] is not None
    )
    # ONE X has an additional bullet-time predicate requiring a real asset path.
    filters = {
        name: resolve_filter(image, slot)
        for name, (slot, _) in CAMERAS.items()
        if name != "ONE X"
    }
    return {
        "worker_sha256": WORKER,
        "arm64_sha256": ARM64,
        "lens_configs": lenses,
        "axes": [
            align_axes(image, gyro, accel, rate)
            for gyro in sorted(gyro_types)
            for accel, rate in [
                ([1, 0, 0], [1, 0, 0]),
                ([0, 1, 0], [0, 1, 0]),
                ([0, 0, 1], [0, 0, 1]),
                ([-0.25, 0.5, 0.75], [1.25, -2.5, 3.75]),
            ]
        ],
        "no_extra_info_filter": filters,
        "subtype_filters": [
            {"subtype": t, "result": subtype_filter(image, filters["X4 Air"], t)}
            for t in (0, 7, 8, 9)
        ],
        "batch_dispatch": [
            dispatch(image, filter_type, timestamps, prior)
            for filter_type, timestamps, prior in [
                (10, [], 1),
                (10, [0], 0),
                (10, [0], 1),
                (10, [0, 1], 1),
                (10, [0, 1, 2], 0),
                (10, [0, 1, 3, 6], 1),
                (10, [0, 0, 0], 1),
                (10, [2, 1, 0], 1),
                (6, [0, 1, 2], 1),
                (21, [0, 1, 2], 1),
            ]
        ],
        "timing": [
            exposure(image, *values)
            for values in [
                (1000, 0, 0.004, 20, 10),
                (1000, 1.2, 0.004, 20, 10),
                (1000, 1.2, 0.004, 20, 6),
                (1000, 1.2, 0.004, 0, 10),
                (2001.25, -0.7, 1 / 30, 21.244, 10),
            ]
        ],
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("worker", type=Path)
    args = parser.parse_args()
    print(json.dumps(references(arm64_image(args.worker)), indent=2, allow_nan=False))
