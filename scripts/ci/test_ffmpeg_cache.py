"""Check FFmpeg SDK relocation and cache identity with the host's native tools."""

import os
import re
import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CACHE = Path(".cache") / (
    "wheel-native" if sys.platform in ("darwin", "win32") else "wheel"
)
configure = runpy.run_path(str(ROOT / "scripts/ci/use-ffmpeg.py"))["configure"]


class PreparedFFmpegTests(unittest.TestCase):
    @unittest.skipUnless(
        (ROOT / CACHE / "sdk-prefix.txt").is_file(), "requires a prepared FFmpeg SDK"
    )
    def test_relocated_sdk_exposes_working_compiler_and_runtime_libraries(self):
        relative = (ROOT / CACHE / "sdk-prefix.txt").read_text(encoding="utf-8").strip()
        original = ROOT / CACHE / relative
        with tempfile.TemporaryDirectory(prefix="FFmpeg relocation ") as directory:
            root = Path(directory).resolve() / "café checkout"
            cache = root / CACHE
            prefix = cache / relative
            shutil.copytree(original, prefix, symlinks=os.name != "nt")
            shutil.copyfile(ROOT / CACHE / "sdk-prefix.txt", cache / "sdk-prefix.txt")
            supplied = os.environ.copy()
            before = supplied.copy()
            exported = configure(root, supplied)
            self.assertEqual(supplied, before)
            variable = {"darwin": "DYLD_FALLBACK_LIBRARY_PATH", "win32": "PATH"}.get(
                sys.platform, "LD_LIBRARY_PATH"
            )
            component = "bin" if sys.platform == "win32" else "lib"
            expected = [str(prefix / component)]
            if before.get(variable):
                expected += before[variable].split(os.pathsep)
            self.assertEqual(exported[variable].split(os.pathsep), expected)
            self.assertEqual(
                exported["PKG_CONFIG_PATH"].split(os.pathsep)[0],
                str(prefix / "lib/pkgconfig"),
            )
            pc = (
                (prefix / "lib/pkgconfig/libavcodec.pc")
                .read_text(encoding="utf-8")
                .splitlines()
            )
            self.assertIn(f"prefix={prefix}", pc)
            env = {**supplied, **exported}
            if sys.platform != "win32":
                subprocess.run(
                    [
                        env.get("PKG_CONFIG", "pkg-config"),
                        "--exists",
                        "libavcodec",
                        "libavutil",
                        "libavformat",
                        "libswscale",
                    ],
                    check=True,
                    env=env,
                )
            if sys.platform == "darwin":
                self.assertTrue(Path(exported["SDKROOT"]).is_dir())
                self.assertTrue(Path(exported["LIBCLANG_PATH"]).is_dir())
            check = """
import ctypes, os, sys
from pathlib import Path
directory = Path(sys.argv[1])
if os.name == "nt":
    handle = os.add_dll_directory(str(directory))
    library = next(directory.glob("*avcodec*.dll"))
else:
    library = directory / ("libavcodec.dylib" if sys.platform == "darwin" else "libavcodec.so")
assert ctypes.CDLL(str(library)).avcodec_version() > 0
"""
            subprocess.run(
                [sys.executable, "-I", "-c", check, prefix / component],
                env=env,
                check=True,
            )

    def test_prefix_cannot_escape_the_extracted_cache(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            cache = root / CACHE
            cache.mkdir(parents=True)
            (cache / "sdk-prefix.txt").write_text("../../../outside", encoding="utf-8")
            with self.assertRaisesRegex(RuntimeError, "invalid prefix"):
                configure(root)


@unittest.skipUnless(os.name == "posix" and shutil.which("bash"), "requires POSIX bash")
class FFmpegCacheTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(prefix="ffmpeg cache ")
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.scripts = self.root / "scripts/ci"
        self.scripts.mkdir(parents=True)
        for name in ("build-wheel.sh", "build-ffmpeg.sh", "ffmpeg-runtime-config.sh"):
            shutil.copyfile(Path(__file__).with_name(name), self.scripts / name)

    def run_script(self, argument, root=None):
        return subprocess.run(
            ["bash", str((root or self.root) / "scripts/ci/build-wheel.sh"), argument],
            text=True,
            capture_output=True,
            timeout=10,
        )

    def key(self, root=None):
        result = self.run_script("--cache-key", root)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertRegex(result.stdout, r"^[a-f0-9]{64}\n$")
        return result.stdout.strip()

    def test_metadata_does_not_start_a_build(self):
        self.key()
        image = self.run_script("--image")
        self.assertEqual(image.returncode, 0, image.stderr)
        self.assertRegex(
            image.stdout, r"^quay.io/pypa/manylinux_2_28_x86_64@sha256:[a-f0-9]{64}\n$"
        )
        for name in ("dist", ".cache", "target"):
            self.assertFalse((self.root / name).exists())

    def test_native_inputs_invalidate_the_sdk(self):
        original_key = self.key()
        for name in ("build-ffmpeg.sh", "ffmpeg-runtime-config.sh"):
            with self.subTest(name=name):
                path = self.scripts / name
                original = path.read_text()
                path.write_text(original + "\n# changed native recipe\n")
                self.assertNotEqual(self.key(), original_key)
                path.write_text(original)
        wrapper = self.scripts / "build-wheel.sh"
        wrapper.write_text(
            re.sub(r"@sha256:[a-f0-9]{64}", "@sha256:" + "0" * 64, wrapper.read_text())
        )
        self.assertNotEqual(self.key(), original_key)

    def test_wheel_and_rust_changes_reuse_the_sdk(self):
        original_key = self.key()
        (self.root / "src-python").mkdir()
        for relative in (
            "Cargo.lock",
            "rust-toolchain.toml",
            "src-python/pyproject.toml",
            "src-python/uv.lock",
        ):
            (self.root / relative).write_text("changed dependency input\n")
        wrapper = self.scripts / "build-wheel.sh"
        wrapper.write_text(wrapper.read_text() + "\n# changed wheel packaging\n")
        self.assertEqual(self.key(), original_key)

    def test_checkout_path_does_not_change_the_key(self):
        relocated = self.root / "another checkout"
        shutil.copytree(self.scripts, relocated / "scripts/ci")
        self.assertEqual(self.key(relocated), self.key())

    def test_missing_native_input_fails(self):
        (self.scripts / "ffmpeg-runtime-config.sh").unlink()
        self.assertNotEqual(self.run_script("--cache-key").returncode, 0)


if __name__ == "__main__":
    unittest.main()
