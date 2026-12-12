"""Installed bindings and native playback of an intact interval of the LFS X4."""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import insta360_rs as api
from media_fixtures import run_tool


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


@unittest.skipUnless("INSTA360_RS_X4_SAMPLE" in os.environ, "real X4 qualification")
class X4RecordingTests(unittest.TestCase):
    def test_installed_bindings_export_stabilized_frames_and_playable_mp4(self):
        source = Path(os.environ["INSTA360_RS_X4_SAMPLE"])
        config = api.StitchConfig(
            backend=api.ProcessingBackend.CPU, width=384, height=192
        )
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            stills = api.export_frames(
                source, root / "frames", indices=[303], config=config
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
                start=10.11,
                duration=0.15,
            )
            self.assertEqual(result.frames_written, 5)
            self.check_movie(source, path)

    def test_selected_frame_uses_the_measured_readout(self):
        source = Path(os.environ["INSTA360_RS_X4_SAMPLE"])
        corrected = {}
        with tempfile.TemporaryDirectory() as directory:
            for name in ("AUTO", "REQUIRED", "OFF"):
                config = api.StitchConfig(
                    backend=api.ProcessingBackend.CPU,
                    stabilization=api.Stabilization.DIRECTION_LOCK,
                    rolling_shutter=getattr(api.RollingShutterCorrection, name),
                    width=384,
                    height=192,
                )
                result = api.export_frames(
                    source, Path(directory) / name, indices=[303], config=config
                )
                corrected[name] = result.outputs[0].read_bytes()
        self.assertEqual(corrected["AUTO"], corrected["REQUIRED"])
        self.assertNotEqual(corrected["AUTO"], corrected["OFF"])

    def test_original_stream_packets_and_both_decoded_lenses(self):
        path = Path(os.environ["INSTA360_RS_X4_SAMPLE"])
        source = api.open_media(path)
        self.assertEqual(
            [stream.info.codec for stream in source.streams], ["hevc", "hevc", "aac"]
        )
        with path.open("rb") as original:
            for stream in source.streams:
                packet = stream.open_packets().read_packet()
                self.assertIsNotNone(packet)
                original.seek(packet.source_position)
                self.assertEqual(packet.data, original.read(len(packet.data)))
        patches = []
        for stream in source.video_streams:
            frame = stream.open_video().frame_at(10.11)
            self.assertEqual((frame.pts, frame.time_base), (303303, (1, 30000)))
            self.assertEqual((frame.width, frame.height), (2880, 2880))
            rgb = frame.data
            self.assertEqual(len(rgb), 3 * 2880 * 2880)
            center = 3 * (1440 * 2880 + 1440)
            patches.append(rgb[center : center + 96])
        self.assertNotEqual(*patches)

    def test_hardware_hevc_when_available(self):
        hardware = set(api.capabilities().hevc_encoders) - {"libkvazaar", "libx265"}
        if not hardware:
            self.skipTest("linked FFmpeg has no hardware HEVC encoder")
        source = Path(os.environ["INSTA360_RS_X4_SAMPLE"])
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "hardware.mp4"
            try:
                api.export_video(
                    source,
                    path,
                    config=api.StitchConfig(
                        backend=api.ProcessingBackend.CPU, width=384, height=192
                    ),
                    audio=api.AudioPolicy.COPY,
                    acceleration=api.MediaAcceleration.HARDWARE,
                    start=10.11,
                    duration=0.15,
                )
            except api.MediaProcessingError as error:
                if "opening every eligible HEVC encoder failed" in str(error):
                    self.skipTest(f"no usable hardware encoder on this host: {error}")
                raise
            self.check_movie(source, path)

    def check_movie(self, source, path):
        desc = inspect(path, "-show_streams", "-show_data")
        video, audio = desc["streams"]
        self.assertEqual(
            (video["codec_tag_string"], video["width"], video["height"]),
            ("hvc1", 384, 192),
        )
        self.assertEqual(audio["codec_name"], "aac")
        config_record = extradata(video)
        self.assertEqual(config_record[0], 1)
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
                if 10.11 <= float(p["pts_time"])
                and float(p["pts_time"]) + float(p["duration_time"]) <= 10.26
            ],
        )
        run_tool("ffmpeg", "-v", "error", "-xerror", "-i", path, "-f", "null", "-")
        if sys.platform == "darwin":
            subprocess.run(
                ["swift", str(Path(__file__).with_name("decode_x4.swift")), str(path)],
                check=True,
                timeout=120,
            )
