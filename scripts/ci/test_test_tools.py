"""Missing fixture capabilities must fail before a suite can silently skip them."""

import importlib.util
from pathlib import Path
import shutil
import unittest
import os
import subprocess
import sys
import tempfile


SPEC = importlib.util.spec_from_file_location(
    "check_test_tools", Path(__file__).with_name("check-test-tools.py")
)
checker = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(checker)


class TestToolTests(unittest.TestCase):
    def test_missing_executables_are_reported_together(self):
        with tempfile.TemporaryDirectory() as empty:
            result = subprocess.run([sys.executable, checker.__file__], cwd=empty,
                                    env={**os.environ, "PATH": empty}, capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Missing media fixture tools: ffmpeg, ffprobe", result.stderr)

    @unittest.skipUnless(shutil.which("ffmpeg"), "requires ffmpeg")
    def test_unknown_encoder_is_rejected_even_when_ffmpeg_exits_successfully(self):
        missing = "insta360-unavailable"
        description = checker.run("ffmpeg", "-hide_banner", "-h", f"encoder={missing}")
        with self.assertRaisesRegex(RuntimeError, missing):
            checker.validate_encoder(missing, description)

    def test_eight_bit_only_hevc_does_not_qualify_ten_bit_fixtures(self):
        with self.assertRaisesRegex(RuntimeError, "10-bit YUV420"):
            checker.validate_encoder("libx265", "Encoder libx265 [libx265 H.265]:\nSupported pixel formats: yuv420p")

    @unittest.skipUnless(shutil.which("ffmpeg") and shutil.which("ffprobe"), "requires media tools")
    def test_installed_tools_generate_and_probe_the_required_fixture(self):
        checker.verify()


if __name__ == "__main__":
    unittest.main()
