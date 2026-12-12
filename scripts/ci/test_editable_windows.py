"""Check native loader registration in the installed Windows editable wheel."""

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


class EditableWheelTests(unittest.TestCase):
    @unittest.skipUnless(sys.platform == "win32", "requires the Windows DLL loader")
    def test_fresh_interpreter_loads_the_registered_ffmpeg_dlls(self):
        # Use the existing checkout SDK and build cache, then inspect the actual
        # installed wheel from a fresh interpreter. The test process does not
        # inherit native loader changes made inside the build backend.
        check = """
import base64, hashlib, importlib.metadata, os, site, sys
from pathlib import Path
import insta360_rs
from insta360_rs import _native
assert Path(_native.__file__).suffix == ".pyd"
assert insta360_rs.capabilities().hevc_encoders
dist = importlib.metadata.distribution("insta360-rs")
paths = {str(file): file for file in dist.files}
assert "insta360_rs.pth" in paths
if "insta360_rs_ffmpeg.pth" in paths:
    hook = paths["insta360_rs_ffmpeg.pth"]
    data = hook.locate().read_bytes()
    assert len(data) == hook.size
    assert hook.hash.mode == "sha256"
    assert base64.urlsafe_b64decode(hook.hash.value + "=") == hashlib.sha256(data).digest()
    handle = sys._insta360_rs_ffmpeg_dlls
    assert Path(handle.path).is_dir()
    site.addsitedir(str(hook.locate().parent))
    assert sys._insta360_rs_ffmpeg_dlls is handle
elif "FFMPEG_DIR" in os.environ:
    assert not list((Path(os.environ["FFMPEG_DIR"]) / "bin").glob("*avcodec*.dll"))
"""
        with tempfile.TemporaryDirectory(prefix="O'Brien editable É ") as directory:
            env = os.environ.copy()
            env.setdefault("UV_PROJECT_ENVIRONMENT", str(Path(directory) / "venv"))
            subprocess.run(
                [
                    "uv",
                    "run",
                    "--locked",
                    "--project",
                    "src-python",
                    "--",
                    "python",
                    "-I",
                    "-c",
                    check,
                ],
                cwd=ROOT,
                check=True,
                env=env,
            )


if __name__ == "__main__":
    unittest.main()
