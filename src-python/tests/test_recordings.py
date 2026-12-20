"""Public installed bindings and independent playback of the camera recordings."""

import functools
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import insta360_rs as api
from export_fixtures import cpu_config, make_recording
from media_fixtures import run_tool

CHECKOUT_RECORDINGS = Path(__file__).resolve().parents[2] / "tests/fixtures/recordings"


def inspect(path, *arguments):
    return json.loads(
        run_tool("ffprobe", "-v", "error", *arguments, "-of", "json", path)
    )


def extradata(stream):
    return bytes.fromhex(
        " ".join(
            line.split(":", 1)[1].strip().split("  ")[0]
            for line in stream["extradata"].splitlines()
            if ":" in line
        )
    )


def catalog():
    manifest = CHECKOUT_RECORDINGS.with_suffix(".json")
    entries = json.loads(manifest.read_text(encoding="utf-8"))
    rows = entries["recordings"]
    for row in rows:
        ((original,),) = entries["layouts"][row["id"]]["chapters"]
        row["filename"] = original["name"]
    if not rows:
        raise ValueError(f"No recordings in {manifest}")
    return rows


@functools.cache
def hardware_encoder_available():
    if not set(api.capabilities().hevc_encoders) - {"libkvazaar", "libx265"}:
        return False
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        source = make_recording(root)
        try:
            api.export_video(
                source,
                root / "control.mp4",
                config=cpu_config(width=384, height=192),
                acceleration=api.MediaAcceleration.HARDWARE,
                duration=0.2,
            )
        except api.MediaProcessingError as error:
            if "opening every eligible HEVC encoder failed" in str(error):
                return False
            raise
    return True


class RecordingChecks:
    stabilization = api.Stabilization.DIRECTION_LOCK

    def setUp(self):
        fixture = self.recording
        name = fixture["id"]
        override = os.environ.get(
            f"INSTA360_RS_{name.upper().replace('-', '_')}_SAMPLE"
        )
        directory = os.environ.get("INSTA360_RS_RECORDINGS_DIR")
        self.source = (
            Path(override)
            if override
            else Path(directory or CHECKOUT_RECORDINGS) / fixture["filename"]
        )
        if not (override or directory):
            if not self.source.exists():
                self.skipTest(f"missing local recording: {self.source.name}")
            with self.source.open("rb") as source:
                if (
                    source.readline(128).rstrip()
                    == b"version https://git-lfs.github.com/spec/v1"
                ):
                    self.skipTest(f"hydrate Git LFS recording: {self.source.name}")
        self.assertEqual(self.source.stat().st_size, fixture["size"])
        self.frame_index = fixture["bindings"]["frame_index"]
        self.start = fixture["bindings"]["start"]
        self.duration = 4.5 * fixture["fps"][1] / fixture["fps"][0]

    def test_installed_bindings_export_frames_and_playable_mp4(self):
        source = self.source
        config = api.StitchConfig(
            backend=api.ProcessingBackend.CPU,
            width=384,
            height=192,
            stabilization=self.stabilization,
        )
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            stills = api.export_frames(
                source, root / "frames", indices=[self.frame_index], config=config
            )
            self.assertEqual(stills.frames_written, 1)
            self.assertEqual(stills.outputs[0].read_bytes()[:8], b"\x89PNG\r\n\x1a\n")
            path = root / "clip.mp4"
            result = api.export_video(
                source,
                path,
                config=config,
                audio=api.AudioPolicy.COPY,
                acceleration=api.MediaAcceleration.SOFTWARE,
                start=self.start,
                duration=self.duration,
            )
            self.assertEqual(result.frames_written, 5)
            self.check_movie(source, path, result.video_bit_depth)
            if self.recording["sdk"]["pixel_format"] != "yuv420p10le":
                return
            if os.environ.get("INSTA360_RS_REQUIRE_MAIN10") == "1":
                self.assertEqual(result.video_bit_depth, api.VideoBitDepth.TEN)
                strict = root / "strict.mp4"
                result = api.export_video(
                    source,
                    strict,
                    config=config,
                    audio=api.AudioPolicy.COPY,
                    acceleration=api.MediaAcceleration.SOFTWARE,
                    bit_depth=api.VideoBitDepth.TEN,
                    start=self.start,
                    duration=self.duration,
                )
                self.assertEqual(result.video_bit_depth, api.VideoBitDepth.TEN)
                self.check_movie(source, strict, result.video_bit_depth)
                raw = run_tool(
                    "ffmpeg",
                    "-v",
                    "error",
                    "-i",
                    strict,
                    "-frames:v",
                    "1",
                    "-pix_fmt",
                    "yuv420p10le",
                    "-f",
                    "rawvideo",
                    "-",
                )
                self.assertEqual(len(raw), 384 * 192 * 3)
                self.assertTrue(
                    any(sample & 3 for sample in raw[0 : 384 * 192 * 2 : 2])
                )
            # The blocking API must report why the same recording lost precision.
            enhanced = root / "enhanced.mp4"
            result = api.export_video(
                source,
                enhanced,
                config=api.StitchConfig(
                    backend=api.ProcessingBackend.CPU,
                    width=384,
                    height=192,
                    stabilization=self.stabilization,
                    color_plus=True,
                ),
                audio=api.AudioPolicy.COPY,
                acceleration=api.MediaAcceleration.SOFTWARE,
                start=self.start,
                duration=self.duration,
            )
            self.assertEqual(result.video_bit_depth, api.VideoBitDepth.EIGHT)
            self.assertTrue(any("Color Plus" in text for text in result.warnings))
            self.check_movie(source, enhanced, result.video_bit_depth)

    def test_original_stream_packets_and_both_decoded_lenses(self):
        path = self.source
        info = api.probe(path)
        self.assertEqual(info.camera_name, self.recording["camera_name"])
        self.assertEqual(info.camera, self.recording["camera_display_name"])
        self.assertEqual(info.firmware, self.recording["firmware"])
        self.assertEqual(
            info.trailer.record_count, len(self.recording["sdk"]["records"])
        )
        self.assertEqual(
            (info.gyro_sample_count, info.exposure_sample_count),
            (self.recording["gyro_count"], self.recording["exposure_count"]),
        )
        source = api.open_media(path)
        streams = self.recording["streams"]
        self.assertEqual(
            [(s.info.kind, s.info.codec) for s in source.streams],
            [(s["kind"], s["codec"]) for s in streams],
        )
        packets = inspect(
            path,
            "-show_packets",
            "-show_entries",
            "packet=stream_index,pts,dts,duration,pos,size",
        )["packets"]
        with path.open("rb") as original:
            for index, (stream, descriptor) in enumerate(
                zip(source.streams, streams, strict=True)
            ):
                expected = [
                    packet for packet in packets if packet["stream_index"] == index
                ]
                self.assertEqual(len(expected), descriptor["packets"])
                reader = stream.open_packets()
                for reference in expected:
                    packet = reader.read_packet()
                    self.assertIsNotNone(packet)
                    self.assertEqual(
                        (
                            packet.pts,
                            packet.dts,
                            packet.duration,
                            packet.source_position,
                        ),
                        tuple(
                            int(reference[k]) for k in ("pts", "dts", "duration", "pos")
                        ),
                    )
                    original.seek(int(reference["pos"]))
                    self.assertEqual(packet.data, original.read(int(reference["size"])))
                self.assertIsNone(reader.read_packet())
        patches = []
        width, height = self.recording["width"], self.recording["height"]
        for stream in source.video_streams:
            frame = stream.open_video().frame_at(self.start)
            reference = [
                p for p in packets if p["stream_index"] == stream.info.stream_index
            ]
            pts = sorted(int(p["pts"]) for p in reference)[self.frame_index]
            self.assertEqual(frame.pts, pts)
            self.assertEqual(
                frame.time_base, tuple(streams[stream.info.stream_index]["time_base"])
            )
            self.assertEqual((frame.width, frame.height), (width, height))
            rgb = frame.data
            self.assertEqual(len(rgb), 3 * width * height)
            center = 3 * ((height // 2) * width + width // 2)
            patches.append(rgb[center : center + 96])
        self.assertNotEqual(*patches)

    def test_explicit_gpu_matches_cpu_on_the_recorded_lenses(self):
        if not api.capabilities().gpu_available:
            self.skipTest("no usable GPU adapter")
        with tempfile.TemporaryDirectory() as root:
            images = []
            rgb_limit = 3
            for backend, effective in (
                (api.ProcessingBackend.CPU, api.EffectiveBackend.CPU),
                (api.ProcessingBackend.GPU, api.EffectiveBackend.GPU),
            ):
                config = api.StitchConfig(
                    backend=backend,
                    width=384,
                    height=192,
                    stabilization=self.stabilization,
                )
                result = api.export_frames(
                    self.source,
                    Path(root) / str(len(images)),
                    indices=[self.frame_index],
                    config=config,
                )
                self.assertEqual(result.backend.selected, effective)
                self.assertIsNone(result.backend.fallback)
                if effective == api.EffectiveBackend.GPU:
                    adapter = result.backend.adapter
                    self.assertIsNotNone(adapter)
                    # Mesa filters 8-bit YUV before RGB conversion. The CPU
                    # filters converted RGB, which can differ at chroma edges.
                    if (
                        adapter.backend == "Vulkan"
                        and adapter.device_type == "Cpu"
                        and self.recording["sdk"]["pixel_format"] == "yuv420p"
                    ):
                        rgb_limit = 4
                pixels = run_tool(
                    "ffmpeg",
                    "-v",
                    "error",
                    "-i",
                    result.outputs[0],
                    "-f",
                    "rawvideo",
                    "-pix_fmt",
                    "rgb24",
                    "-",
                )
                self.assertEqual(len(pixels), 384 * 192 * 3)
                self.assertGreater(max(pixels) - min(pixels), 64)
                images.append(pixels)
            deltas = [a - b for a, b in zip(*images, strict=True)]
            differences = sorted(map(abs, deltas))
            self.assertLessEqual(sum(differences) / len(differences), 1.0)
            self.assertLessEqual(differences[len(differences) * 99 // 100], rgb_limit)
            # Compare BT.709 luma separately to catch displaced detail even
            # when the RGB tail includes chroma interpolation differences.
            luma = sorted(
                abs(0.2126 * r + 0.7152 * g + 0.0722 * b)
                for r, g, b in zip(deltas[::3], deltas[1::3], deltas[2::3], strict=True)
            )
            self.assertLessEqual(luma[len(luma) * 99 // 100], 3)

    def test_hardware_hevc_when_available(self):
        if not hardware_encoder_available():
            self.skipTest("no usable hardware HEVC encoder for the independent control")
        source = self.source
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "hardware.mp4"
            result = api.export_video(
                source,
                path,
                config=api.StitchConfig(
                    backend=api.ProcessingBackend.CPU,
                    width=384,
                    height=192,
                    stabilization=self.stabilization,
                ),
                audio=api.AudioPolicy.COPY,
                acceleration=api.MediaAcceleration.HARDWARE,
                start=self.start,
                duration=self.duration,
            )
            self.check_movie(source, path, result.video_bit_depth)

    def check_movie(self, source, path, depth):
        desc = inspect(path, "-show_streams", "-show_data")
        video, audio = desc["streams"]
        self.assertEqual(
            (video["codec_tag_string"], video["width"], video["height"]),
            ("hvc1", 384, 192),
        )
        self.assertEqual(audio["codec_name"], "aac")
        config_record = extradata(video)
        self.assertEqual(config_record[0], 1)
        self.assertIn(depth, (api.VideoBitDepth.EIGHT, api.VideoBitDepth.TEN))
        if depth == api.VideoBitDepth.TEN:
            self.assertEqual(self.recording["sdk"]["pixel_format"], "yuv420p10le")
            self.assertEqual(video["pix_fmt"], "yuv420p10le")
            self.assertEqual(video["profile"], "Main 10")
        else:
            self.assertEqual(video["pix_fmt"], "yuv420p")
        offset = 23
        parameter_sets = set()
        for _ in range(config_record[22]):
            nal_type = config_record[offset] & 63
            if nal_type in {32, 33, 34}:
                self.assertTrue(config_record[offset] & 0x80)  # array_completeness
            count = int.from_bytes(config_record[offset + 1 : offset + 3], "big")
            offset += 3
            for _ in range(count):
                size = int.from_bytes(config_record[offset : offset + 2], "big")
                self.assertGreater(size, 1)
                self.assertEqual((config_record[offset + 2] >> 1) & 63, nal_type)
                parameter_sets.add(nal_type)
                offset += 2 + size
        self.assertEqual(offset, len(config_record))
        self.assertTrue({32, 33, 34}.issubset(parameter_sets))
        length_size = 1 + (config_record[21] & 3)
        packets = inspect(path, "-select_streams", "v:0", "-show_packets")["packets"]
        self.assertEqual(len(packets), 5)
        with path.open("rb") as mp4:
            for packet in packets:
                mp4.seek(int(packet["pos"]))
                data = mp4.read(int(packet["size"]))
                pos = 0
                while pos < len(data):
                    length = int.from_bytes(data[pos : pos + length_size], "big")
                    pos += length_size
                    self.assertGreater(length, 1)
                    self.assertNotIn((data[pos] >> 1) & 63, {32, 33, 34})
                    pos += length
                self.assertEqual(pos, len(data))
        audio_args = (
            "-select_streams",
            "a:0",
            "-show_packets",
            "-show_data_hash",
            "sha256",
        )
        original = inspect(source, *audio_args)["packets"]
        copied = inspect(path, *audio_args)["packets"]
        self.assertGreater(len(copied), 0)
        self.assertEqual(
            [p["data_hash"] for p in copied],
            [
                p["data_hash"]
                for p in original
                if self.start <= float(p["pts_time"])
                and float(p["pts_time"]) + float(p["duration_time"])
                <= self.start + self.duration
            ],
        )
        run_tool("ffmpeg", "-v", "error", "-xerror", "-i", path, "-f", "null", "-")
        if sys.platform == "darwin":
            subprocess.run(
                [
                    "swift",
                    str(Path(__file__).with_name("decode_recording.swift")),
                    str(path),
                ],
                check=True,
                timeout=120,
            )

    def test_recorded_motion_and_readout_policy(self):
        supported = self.recording["motion"] == "global_readout"
        frames = {}
        with tempfile.TemporaryDirectory() as directory:
            for mode in ("AUTO", "OFF", "REQUIRED"):
                config = api.StitchConfig(
                    backend=api.ProcessingBackend.CPU,
                    width=384,
                    height=192,
                    stabilization=self.stabilization,
                    rolling_shutter=getattr(api.RollingShutterCorrection, mode),
                )
                out = Path(directory) / mode
                if mode == "REQUIRED" and not supported:
                    with self.assertRaisesRegex(
                        api.MissingCapabilityError, "(?i)readout|rolling.shutter"
                    ):
                        api.export_frames(
                            self.source, out, indices=[self.frame_index], config=config
                        )
                    self.assertFalse(list(out.glob("*.png")))
                else:
                    result = api.export_frames(
                        self.source, out, indices=[self.frame_index], config=config
                    )
                    frames[mode] = result.outputs[0].read_bytes()
        if supported:
            self.assertEqual(frames["AUTO"], frames["REQUIRED"])
            self.assertNotEqual(frames["AUTO"], frames["OFF"])
        else:
            self.assertEqual(frames["AUTO"], frames["OFF"])


# Both unittest and pytest discover module-level TestCase classes. Publish one
# per catalog entry so each runner reports and selects the same camera cases.
RECORDING_CASES = {}
for row in catalog():
    name = f"TestRecording_{row['id'].replace('-', '_')}"
    RECORDING_CASES[name] = type(
        name,
        (RecordingChecks, unittest.TestCase),
        {"recording": row, "__module__": __name__},
    )
globals().update(RECORDING_CASES)


def required_ids():
    names = [
        "test_installed_bindings_export_frames_and_playable_mp4",
        "test_original_stream_packets_and_both_decoded_lenses",
        "test_recorded_motion_and_readout_policy",
    ]
    if api.capabilities().gpu_available:
        names.append("test_explicit_gpu_matches_cpu_on_the_recorded_lenses")
    if hardware_encoder_available():
        names.append("test_hardware_hevc_when_available")
    required = {case(name).id() for case in RECORDING_CASES.values() for name in names}
    if not required:
        raise RuntimeError(
            "Recording qualification requires the LFS catalog and its tests"
        )
    return required
