"""Verify qualification errors using actual feature-limited native wheels."""

import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
PACKAGE = ROOT / "src-python"
RUNNER = PACKAGE / "scripts/run-tests.py"
SMOKE = ROOT / "scripts/ci/smoke-wheel.py"


def check_feature_wheels():
    """Build into the isolated uv environment created by the test below."""
    env = runpy.run_path(str(ROOT / "scripts/ci/ffmpeg_build_env.py"))["prepare_environment"]()
    for key in ("INSTA360_RS_REQUIRE_GPU", "INSTA360_RS_REQUIRE_AI_STITCHING",
                "INSTA360_RS_REQUIRE_UNDERWATER_AI"):
        env.pop(key, None)
    checks = [
        ("extension-module,ai-stitching", "INSTA360_RS_REQUIRE_UNDERWATER_AI",
         "requires the compiled underwater AI engine", "wheel must include the underwater AI engine"),
        ("extension-module,underwater-ai", "INSTA360_RS_REQUIRE_AI_STITCHING",
         "requires AI stitching", "wheel must include AI stitching"),
    ]
    media = runpy.run_path(str(PACKAGE / "tests/media_fixtures.py"))
    for features, requirement, suite_error, smoke_error in checks:
        with tempfile.TemporaryDirectory(prefix="insta360-feature-wheel-") as temporary:
            destination = Path(temporary)
            video = destination / "video.mp4"
            media["generate_media"](video)
            recording = destination / "recording.insv"
            recording.write_bytes(video.read_bytes() + media["v3_tail"]())
            subprocess.run(
                [sys.executable, "-m", "maturin", "build", "--release", "--locked",
                 *(["--strip"] if sys.platform != "darwin" else []),
                 "--features", features, "--compatibility", "off",
                 *(["--auditwheel", "repair"] if sys.platform in ("darwin", "win32") else []),
                 "--interpreter", sys.executable, "--out", destination],
                env=env, cwd=PACKAGE, check=True,
            )
            wheel, = destination.glob("*.whl")
            subprocess.run(
                ["uv", "pip", "install", "--python", sys.executable, "--offline",
                 "--no-deps", "--reinstall", wheel], env=env, check=True,
            )
            for script, arguments, reason in [(RUNNER, [], suite_error), (SMOKE, [recording], smoke_error)]:
                result = subprocess.run(
                    [sys.executable, "-I", script, *arguments], cwd=destination,
                    env={**env, requirement: "1"}, capture_output=True, text=True, timeout=30,
                )
                if result.returncode == 0 or reason not in result.stderr:
                    raise AssertionError(
                        f"{features}: {script.name} exited {result.returncode}, expected {reason!r}\n"
                        f"stdout: {result.stdout}\nstderr: {result.stderr}"
                    )


class WheelCapabilityTests(unittest.TestCase):
    def test_feature_limited_wheels_fail_the_required_qualification(self):
        subprocess.run(
            ["uv", "run", "--project", PACKAGE, "--locked", "--isolated", "--only-group", "wheel",
             "--python", sys.executable, "--", "python", Path(__file__).resolve(), "--check-features"],
            check=True, cwd=ROOT,
        )

    def test_missing_native_installation_and_tools_are_actionable(self):
        with tempfile.TemporaryDirectory() as directory:
            for args, env, error in [
                (["-S"], os.environ, "Install or rebuild insta360-rs"),
                ([], {**os.environ, "PATH": directory}, "Python media tests require PATH tools"),
            ]:
                result = subprocess.run(
                    [sys.executable, "-I", *args, RUNNER], cwd=directory, env=env,
                    capture_output=True, text=True, timeout=10,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(error, result.stderr)


if __name__ == "__main__":
    if sys.argv[1:] == ["--check-features"]:
        check_feature_wheels()
    else:
        unittest.main()
