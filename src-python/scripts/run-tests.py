"""Run the native Python suite with mandatory media-test prerequisites.

Install the extension into the active interpreter first. CI and manual test
runs use this entry point so missing codecs/tools fail visibly.
"""

import argparse
import importlib.machinery
import os
import shutil
import sys
import unittest
from pathlib import Path


def main(require_recordings=False):
    missing = [tool for tool in ("ffmpeg", "ffprobe") if not shutil.which(tool)]
    if missing:
        raise RuntimeError(
            "Python media tests require PATH tools: " + ", ".join(missing)
        )

    try:
        import insta360_rs
        from insta360_rs import _native
    except ImportError as error:
        raise RuntimeError(
            "Install or rebuild insta360-rs in this Python environment before testing"
        ) from error
    if not any(
        str(_native.__file__).endswith(suffix)
        for suffix in importlib.machinery.EXTENSION_SUFFIXES
    ):
        raise RuntimeError("Python tests require the compiled native extension")
    capabilities = insta360_rs.capabilities()
    if (
        os.environ.get("INSTA360_RS_REQUIRE_GPU") == "1"
        and not capabilities.gpu_available
    ):
        raise RuntimeError("Python suite requires a usable GPU adapter")
    if (
        os.environ.get("INSTA360_RS_REQUIRE_UNDERWATER_AI") == "1"
        and not capabilities.underwater_ai_compiled
    ):
        raise RuntimeError("Python suite requires the compiled underwater AI engine")
    if os.environ.get("INSTA360_RS_REQUIRE_AI_STITCHING") == "1":
        reason = insta360_rs.SeamMode.AI.unavailable_reason()
        if reason is not None:
            raise RuntimeError(f"Python suite requires AI stitching: {reason}")
    if not {"libx265", "libkvazaar"} & set(capabilities.hevc_encoders):
        raise RuntimeError(
            "Python video tests require software HEVC in the linked FFmpeg libraries "
            "(libx265 or libkvazaar)"
        )
    print(f"Testing installed extension: {_native.__file__}", flush=True)
    gpu_status = (
        "GPU execution available"
        if capabilities.gpu_available
        else "No GPU adapter available; GPU execution tests cannot qualify this host"
    )
    print(gpu_status, flush=True)
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a", encoding="utf-8") as destination:
            print(f"Python {sys.version.split()[0]}: {gpu_status}.", file=destination)

    tests = Path(__file__).resolve().parents[1] / "tests"
    suite = unittest.defaultTestLoader.discover(str(tests))
    if suite.countTestCases() == 0:
        raise RuntimeError(f"No Python tests discovered in {tests}")
    required = set()
    if require_recordings:
        from test_recordings import required_ids

        required = required_ids()

    class QualificationResult(unittest.TextTestResult):
        def addSuccess(self, test):
            required.discard(test.id())
            super().addSuccess(test)

    result = unittest.TextTestRunner(verbosity=2, resultclass=QualificationResult).run(
        suite
    )
    if required:
        raise RuntimeError(
            "Required camera tests did not pass: " + ", ".join(sorted(required))
        )
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--require-recordings",
        action="store_true",
        help="require an installed-wheel qualification run on every cataloged LFS recording",
    )
    sys.exit(main(require_recordings=parser.parse_args().require_recordings))
