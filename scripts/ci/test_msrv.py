"""Exercise compiler declaration validation and the real rustup failure path."""

import importlib.util
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("check-msrv.py")
spec = importlib.util.spec_from_file_location("check_msrv", SCRIPT)
msrv = importlib.util.module_from_spec(spec)
spec.loader.exec_module(msrv)


class MsrvCheckTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.manifest = self.root / "Cargo.toml"

    def version(self, value):
        self.manifest.write_text(f'[workspace.package]\nrust-version = "{value}"\n')

    def test_manifest_selects_exact_compiler(self):
        for declared, compiler in (("1.90", "1.90.0"), ("1.95.2", "1.95.2")):
            with self.subTest(declared=declared):
                self.version(declared)
                self.assertEqual(msrv.declared_toolchain(self.root), compiler)

    def test_invalid_minimum_fails_without_requiring_rustup(self):
        for value in ("stable", "1", "1.90 --help", "1.90.0-nightly"):
            with self.subTest(value=value):
                self.version(value)
                with self.assertRaisesRegex(ValueError, "numeric Rust release"):
                    msrv.check(self.root)

    def test_failed_install_propagates_without_running_a_different_compiler(self):
        self.version("1.999.999")
        empty_dist = self.root / "distribution"
        empty_dist.mkdir()
        result = subprocess.run(
            [sys.executable, SCRIPT, "--root", self.root],
            env={**os.environ, "RUSTUP_HOME": str(self.root / "rustup"),
                 "RUSTUP_DIST_SERVER": empty_dist.as_uri()},
            text=True, capture_output=True, timeout=30,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("rustup", result.stderr)
        self.assertIn("1.999.999", result.stderr)
        self.assertFalse((self.root / "target").exists())


if __name__ == "__main__":
    unittest.main()
