"""Exercise local Clippy's compiler environment with the native host tools."""

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import ffmpeg_build_env

ROOT = Path(__file__).resolve().parents[2]
RUNNER = ROOT / "scripts/ci/run-clippy.py"


class ClippyRunnerTests(unittest.TestCase):
    def test_native_environment_resolves_ffmpeg_and_preserves_caller_config(self):
        # The Clippy hook has its own locked CMake group. Use that exact group in
        # an isolated uv environment so testing cannot change a developer's venv.
        check = """
import os, pathlib, runpy, subprocess, sys
original = os.environ.copy()
prepare = runpy.run_path("scripts/ci/ffmpeg_build_env.py")["prepare_environment"]
env = prepare()
assert prepare() == env
assert os.environ.copy() == original
for name in ("CARGO_TARGET_DIR", "RUSTFLAGS", "CC", "CXX", "SDKROOT"):
    if original.get(name):
        assert env[name] == original[name], name
if sys.platform == "darwin":
    assert pathlib.Path(env["SDKROOT"]).is_dir()
if env.get("FFMPEG_DIR"):
    assert (pathlib.Path(env["FFMPEG_DIR"]) / "include/libavcodec/avcodec.h").is_file()
else:
    subprocess.run([env.get("PKG_CONFIG", "pkg-config"), "--exists",
                    "libavcodec", "libavformat", "libavutil", "libswscale"], env=env, check=True)
"""
        subprocess.run(
            [
                "uv",
                "run",
                "--project",
                "src-python",
                "--locked",
                "--isolated",
                "--only-group",
                "native-cmake",
                "--",
                "python",
                "-c",
                check,
            ],
            cwd=ROOT,
            check=True,
        )

    def test_explicit_discovery_settings_are_preserved(self):
        with tempfile.TemporaryDirectory() as directory:
            for name in (
                "FFMPEG_DIR",
                "PKG_CONFIG_PATH",
                "PKG_CONFIG_LIBDIR",
                "TARGET_PKG_CONFIG_LIBDIR",
                "HOST_PKG_CONFIG_PATH",
                "PKG_CONFIG_aarch64-apple-darwin",
                "VCPKG_ROOT",
                "VCPKGRS_TRIPLET",
            ):
                with self.subTest(setting=name):
                    env = {name: directory}
                    ffmpeg_build_env.prepare_ffmpeg(env)
                    self.assertEqual(env, {name: directory})

    def test_missing_cargo_reports_an_actionable_failure(self):
        with tempfile.TemporaryDirectory() as directory:
            env = {
                **os.environ,
                "PATH": directory,
                "SDKROOT": directory,
                "FFMPEG_DIR": directory,
            }
            proc = subprocess.run(
                [sys.executable, RUNNER],
                env=env,
                cwd=ROOT,
                capture_output=True,
                text=True,
            )
            self.assertEqual(proc.returncode, 1, proc.stderr)
            self.assertIn("Clippy native setup failed", proc.stderr)
