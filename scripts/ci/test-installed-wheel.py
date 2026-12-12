"""Install one exact repaired wheel into a fresh environment and qualify it."""

import argparse
import subprocess
import tempfile
from pathlib import Path

from wheel_artifacts import ABIS, PACKAGE_TESTS

ROOT = Path(__file__).resolve().parents[2]
PACKAGE = ROOT / "src-python"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("python", choices=PACKAGE_TESTS["TEST_PYTHONS"])
    parser.add_argument("abi", choices=ABIS)
    parser.add_argument("--dist", type=Path, default=ROOT / "dist")
    parser.add_argument("--smoke", type=Path, help="Run the smoke check on this generated fixture")
    args = parser.parse_args()
    wheel, = args.dist.resolve().glob(f"insta360_rs-*-{args.abi}-*.whl")
    print(f"Testing {wheel.name} on CPython {args.python}", flush=True)
    with tempfile.TemporaryDirectory(prefix="installed-wheel-") as temporary:
        venv = Path(temporary) / "venv"
        python = PACKAGE_TESTS["install_wheel"](wheel, venv, args.python)
        if args.smoke:
            test = [ROOT / "scripts/ci/smoke-wheel.py", args.smoke.resolve()]
        else:
            test = [PACKAGE / "scripts/run-tests.py", "--require-recordings"]
        subprocess.run(
            [python, "-I", "-X", "faulthandler", *test, "--expected-python", args.python],
            cwd=temporary, check=True,
        )


if __name__ == "__main__":
    main()
