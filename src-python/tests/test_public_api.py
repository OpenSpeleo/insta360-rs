"""Check the installed distribution and the Python-to-native call contract."""

import ast
import importlib.machinery
import importlib.metadata
import inspect
import os
import sys
import sysconfig
import unittest
from pathlib import Path, PurePath

import insta360_rs as sdk
from export_fixtures import (
    ExportFixtureMixin,
    calibrated_metadata,
    cpu_config,
    media_description,
    trailer,
)
from insta360_rs import _native
from media_fixtures import run_tool


class InstalledApiTests(unittest.TestCase):
    def test_linked_mnn_version_matches_runtime_capability(self):
        if sdk.capabilities().underwater_ai_compiled:
            self.assertEqual(sdk.mnn_runtime_version(), "3.6.2")
        else:
            with self.assertRaises(sdk.MissingCapabilityError):
                sdk.mnn_runtime_version()

    def test_real_extension_and_distribution_version(self):
        free_threaded = sysconfig.get_config_var("Py_GIL_DISABLED")
        if sys.version_info[:2] == (3, 15) and free_threaded:
            self.assertFalse(sys._is_gil_enabled(), "Expected a free-threaded import")
        self.assertTrue(
            any(
                str(_native.__file__).endswith(suffix)
                for suffix in importlib.machinery.EXTENSION_SUFFIXES
            )
        )
        self.assertEqual(sdk.__version__, _native.__version__)
        self.assertEqual(sdk.__version__, importlib.metadata.version("insta360-rs"))
        self.assertEqual(
            importlib.metadata.metadata("insta360-rs")["Requires-Python"], ">=3.11"
        )

    def test_every_export_is_available_and_star_import_agrees(self):
        self.assertEqual(len(sdk.__all__), len(set(sdk.__all__)))
        namespace = {}
        exec("from insta360_rs import *", namespace)
        self.assertEqual(set(namespace) - {"__builtins__"}, set(sdk.__all__))
        for name in sdk.__all__:
            with self.subTest(name=name):
                self.assertIs(namespace[name], getattr(sdk, name))
                if hasattr(_native, name):
                    self.assertIs(getattr(sdk, name), getattr(_native, name))

    def assert_signature_matches_stub(self, function, stub):
        params = inspect.signature(function).parameters
        expected = [arg.arg for arg in stub.args.args if arg.arg != "self"]
        expected.extend(arg.arg for arg in stub.args.kwonlyargs)
        self.assertEqual(list(params), expected)
        for arg in stub.args.kwonlyargs:
            self.assertEqual(params[arg.arg].kind, inspect.Parameter.KEYWORD_ONLY)

    def test_installed_typing_contract_covers_exports_members_and_signatures(self):
        package = Path(sdk.__file__).parent
        self.assertTrue((package / "py.typed").is_file())
        tree = ast.parse((package / "__init__.pyi").read_text(encoding="utf-8"))
        names = set()
        for node in tree.body:
            if isinstance(node, (ast.FunctionDef, ast.ClassDef)):
                names.add(node.name)
            elif isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name):
                names.add(node.target.id)
            if isinstance(node, ast.ClassDef):
                runtime = getattr(sdk, node.name)
                for member in node.body:
                    name = (
                        member.name
                        if isinstance(member, ast.FunctionDef)
                        else member.target.id
                        if isinstance(member, ast.AnnAssign)
                        else None
                    )
                    if name:
                        with self.subTest(type=node.name, member=name):
                            self.assertTrue(hasattr(runtime, name))
                    if isinstance(member, ast.FunctionDef) and member.args.kwonlyargs:
                        factory = (
                            runtime if name == "__init__" else getattr(runtime, name)
                        )
                        self.assert_signature_matches_stub(factory, member)
            if isinstance(node, ast.FunctionDef) and node.name != "capabilities":
                self.assert_signature_matches_stub(getattr(sdk, node.name), node)
        self.assertEqual(names, set(sdk.__all__))

    def test_exception_hierarchy_and_messages(self):
        for name in [name for name in sdk.__all__ if name.endswith("Error")]:
            with self.subTest(name=name):
                error_type = getattr(sdk, name)
                self.assertTrue(issubclass(error_type, sdk.Insta360Error))
                self.assertEqual(str(error_type("native details")), "native details")
        self.assertTrue(issubclass(sdk.GpuUnavailableError, sdk.MissingCapabilityError))
        self.assertTrue(issubclass(sdk.GpuProcessingError, sdk.MediaProcessingError))
        self.assertTrue(issubclass(sdk.Insta360Error, Exception))
        self.assertFalse(issubclass(sdk.Insta360IOError, OSError))


class WrapperContractTests(ExportFixtureMixin, unittest.TestCase):
    def test_all_path_apis_accept_singles_and_explicit_pairs(self):
        single = self.root / "source café.insv"
        single.write_bytes(self.source.read_bytes())
        with os.scandir(self.root) as entries:
            directory_entry = next(entries)
        pair = []
        for lens in range(2):
            path = self.root / f"VID_20260101_120000_{lens}0_001.insv"
            run_tool(
                "ffmpeg",
                "-v",
                "error",
                "-i",
                single,
                "-map",
                f"0:v:{lens}",
                "-c",
                "copy",
                "-f",
                "mp4",
                path,
            )
            with path.open("ab") as output:
                output.write(trailer(calibrated_metadata(split=True)))
            pair.append(path)

        for index, (inputs, paths) in enumerate(
            (
                (str(single), [single]),
                (single, [single]),
                (directory_entry, [single]),
                ([directory_entry], [single]),
                ([str(pair[0]), pair[1]], pair),
                ((pair[1], str(pair[0])), pair),
            )
        ):
            with self.subTest(inputs=inputs):
                root = self.root / f"outputs café {index}"
                root.mkdir()
                self.assertEqual(sdk.probe(inputs).inputs, paths)
                videos = sdk.open_media(inputs).video_streams
                self.assertEqual(len(videos), 2)
                # Windows canonical paths can carry a verbatim path prefix.
                expected_sources = paths if len(paths) == 2 else paths * 2
                for video, path in zip(videos, expected_sources, strict=True):
                    self.assertTrue(video.source_path.is_absolute())
                    self.assertTrue(video.source_path.samefile(path))

                archive = sdk.extract(inputs, PurePath(root, "archive"))
                self.assertEqual(archive.input_count, len(paths))
                self.assertTrue(archive.manifest_path.is_file())
                for export in (sdk.export_frames, sdk.start_export_frames):
                    images = root / export.__name__
                    result = export(
                        inputs, PurePath(images), indices=(2,), config=cpu_config()
                    )
                    if isinstance(result, sdk.ExportJob):
                        result = result.wait()
                    self.assert_cpu_result(result, 1)
                    self.assertIsNone(result.video_bit_depth)
                    self.assertEqual(result.outputs, [images / "frame_00000002.png"])
                    self.assertTrue(
                        result.outputs[0].read_bytes().startswith(b"\x89PNG")
                    )
                for export in (sdk.export_video, sdk.start_export_video):
                    movie = root / f"{export.__name__}.mp4"
                    result = export(
                        inputs,
                        PurePath(movie),
                        config=cpu_config(),
                        quality=31,
                        audio=sdk.AudioPolicy.DROP,
                        start=0.2,
                        duration=0.3,
                        acceleration=sdk.MediaAcceleration.SOFTWARE,
                        bit_depth=sdk.VideoBitDepth.EIGHT,
                    )
                    if isinstance(result, sdk.ExportJob):
                        result = result.wait()
                    self.assert_cpu_result(result, 3)
                    self.assertEqual(result.video_bit_depth, sdk.VideoBitDepth.EIGHT)
                    self.assertEqual(result.outputs, [movie])
                    (stream,) = media_description(movie)["streams"]
                    self.assertEqual(
                        (stream["codec_name"], int(stream["nb_read_frames"])),
                        ("hevc", 3),
                    )
                    self.assertAlmostEqual(float(stream["duration"]), 0.3)

    def test_frame_options_apply_to_foreground_and_background_exports(self):
        selections = [
            ({"indices": (4, 2, 4)}, ["00000002", "00000004"]),
            ({"timestamps": (0.35, 0.15)}, ["0000000000150000", "0000000000350000"]),
            (
                {"start": 0.2, "end": 0.6, "fps": 5},
                ["0000000000200000", "0000000000400000", "0000000000600000"],
            ),
        ]
        for export in (sdk.export_frames, sdk.start_export_frames):
            for selection, names in selections:
                with self.subTest(api=export.__name__, selection=selection):
                    target = self.root / export.__name__ / next(iter(selection))
                    result = export(
                        self.source,
                        target,
                        config=cpu_config(),
                        format=sdk.ImageFormat.JPEG,
                        quality=37,
                        scale_width=32,
                        **selection,
                    )
                    if isinstance(result, sdk.ExportJob):
                        result = result.wait()
                    self.assert_cpu_result(result, len(names))
                    self.assertEqual(
                        [path.name for path in result.outputs],
                        [f"frame_{name}.jpg" for name in names],
                    )
                    (stream,) = media_description(result.outputs[0])["streams"]
                    self.assertEqual(
                        (stream["codec_name"], stream["width"], stream["height"]),
                        ("mjpeg", 32, 16),
                    )

    def test_invalid_paths_and_native_errors_through_every_public_operation(self):
        class InvalidPath(os.PathLike):
            def __fspath__(self):
                return 42

        output = self.root / "output"
        missing = self.root / "missing café.insv"
        for operation, args, options in (
            (sdk.probe, (), {}),
            (sdk.open_media, (), {}),
            (sdk.extract, (output,), {}),
            (sdk.export_video, (output,), {}),
            (sdk.start_export_video, (output,), {}),
            (sdk.export_frames, (output,), {"indices": [0]}),
            (sdk.start_export_frames, (output,), {"indices": [0]}),
        ):
            for invalid in (None, 42, b"bytes.insv", [object()], InvalidPath()):
                with (
                    self.subTest(api=operation.__name__, invalid=invalid),
                    self.assertRaises(TypeError),
                ):
                    operation(invalid, *args, **options)
            with (
                self.subTest(api=operation.__name__),
                self.assertRaises(sdk.Insta360IOError) as error,
            ):
                result = operation(missing, *args, **options)
                if isinstance(result, sdk.ExportJob):
                    result.wait()
            self.assertIn(missing.name, str(error.exception))
            self.assertFalse(output.exists())


if __name__ == "__main__":
    unittest.main()
