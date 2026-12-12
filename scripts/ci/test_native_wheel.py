"""Verify native dependency target propagation and release notice checks."""

import importlib.util
import shutil
import tempfile
import unittest
from pathlib import Path

SPEC = importlib.util.spec_from_file_location(
    "build_native_wheel", Path(__file__).with_name("build-native-wheel.py")
)
native = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(native)


class NativeWheelTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="native wheel test ")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)

    def test_native_cache_key_tracks_the_native_recipe(self):
        scripts = self.root / "scripts/ci"
        scripts.mkdir(parents=True)
        for name in ("build-ffmpeg-native.sh", "ffmpeg-runtime-config.sh", "build-native-wheel.py"):
            shutil.copyfile(Path(__file__).with_name(name), scripts / name)
        spec = importlib.util.spec_from_file_location("native_recipe", scripts / "build-native-wheel.py")
        recipe = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(recipe)
        cmake = shutil.which("cmake")
        self.assertIsNotNone(cmake)
        environment = {"MACOSX_DEPLOYMENT_TARGET": "11.0"}
        key = recipe.native_cache_key(environment, cmake)
        self.assertRegex(key, r"^[a-f0-9]{64}$")
        self.assertEqual(key, native.native_cache_key(environment, cmake))
        for name in ("build-ffmpeg-native.sh", "ffmpeg-runtime-config.sh"):
            with self.subTest(name=name):
                file = scripts / name
                original = file.read_bytes()
                file.write_bytes(original + b"\n# updated recipe\n")
                self.assertNotEqual(recipe.native_cache_key(environment, cmake), key)
                file.write_bytes(original)
        (self.root / "Cargo.lock").touch()
        self.assertEqual(recipe.native_cache_key(environment, cmake), key)
        self.assertNotEqual(recipe.native_cache_key({"MACOSX_DEPLOYMENT_TARGET": "12.0"}, cmake), key)

    def test_incomplete_sdk_is_not_published(self):
        with self.assertRaisesRegex(RuntimeError, "incomplete"):
            native.archive_sdk(self.root, self.root / "prefix", self.root / "out")
        self.assertFalse((self.root / "out").exists())

if __name__ == "__main__":
    unittest.main()
