"""Exercise a repaired wheel on a host without any FFmpeg shared libraries."""

import argparse
import runpy
from importlib.metadata import distribution
from pathlib import Path
import tempfile


def smoke(source: Path, expected_python=None) -> None:
    runner = Path(__file__).resolve().parents[2] / "src-python/scripts/run-tests.py"
    check_runtime = runpy.run_path(str(runner))["check_runtime"]
    check_runtime(expected_python)
    import insta360_rs

    check_runtime(expected_python, insta360_rs._native)
    capabilities = insta360_rs.capabilities()
    print(capabilities)
    assert capabilities.underwater_ai_compiled, "wheel must include the underwater AI engine"
    reason = insta360_rs.SeamMode.AI.unavailable_reason()
    assert reason is None, f"wheel must include AI stitching: {reason}"
    info = insta360_rs.probe(source)
    assert info.video_tracks, "fixture must contain a video track"
    media = insta360_rs.open_media(source)
    frame = media.video_streams[0].open_video().read_frame()
    assert frame is not None and frame.width == 32 and frame.height == 16
    with tempfile.TemporaryDirectory() as directory:
        report = insta360_rs.extract(source, Path(directory) / "extracted")
        assert report.stream_count == 1
        assert report.manifest_path.is_file()
    files = distribution("insta360-rs").files
    assert files is not None
    assert any(str(path).endswith("py.typed") for path in files)
    assert any(str(path).endswith("__init__.pyi") for path in files)
    check_runtime(expected_python, insta360_rs._native)
    print("Repaired wheel: AI capabilities, import, probe, decode, extraction, and typing files passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--expected-python")
    smoke(**vars(parser.parse_args()))
