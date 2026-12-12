#!/usr/bin/env python3
"""Prepare FFmpeg discovery and run the complete workspace Clippy check."""

import subprocess  # nosec B404
import sys

import ffmpeg_build_env


def main() -> int:
    try:
        env = ffmpeg_build_env.prepare_environment()
        return subprocess.run(
            [
                "cargo",
                "clippy",
                "--workspace",
                "--locked",
                "--all-targets",
                "--all-features",
                "--",
                "-D",
                "warnings",
            ],
            cwd=ffmpeg_build_env.ROOT,
            env=env,
            check=False,
        ).returncode  # nosec B603 B607
    except subprocess.CalledProcessError as error:
        print(f"Clippy native setup failed: {error}", file=sys.stderr)
        return error.returncode
    except (OSError, RuntimeError) as error:
        print(f"Clippy native setup failed: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
