"""Tests for the strict archive size and extracted-source package checks."""

import importlib.util
import io
from pathlib import Path
import tarfile
import tempfile
import tomllib
import unittest
import json
import subprocess

spec = importlib.util.spec_from_file_location(
    "check_packages", Path(__file__).with_name("check-packages.py")
)
packages = importlib.util.module_from_spec(spec)
spec.loader.exec_module(packages)


class PackageChecksTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)

    def test_every_publishable_workspace_member_has_extracted_archive_verification(self):
        root = Path(__file__).resolve().parents[2]
        manifest = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
        published = set()
        for relative in manifest["workspace"]["members"]:
            package = tomllib.loads(
                (root / relative / "Cargo.toml").read_text(encoding="utf-8")
            )["package"]
            if package.get("publish") is not False:
                published.add(relative)
        self.assertEqual(set(packages.PACKAGE_PATHS), published)
        self.assertEqual(len(packages.PACKAGE_PATHS), len(published))
        self.assertEqual(packages.PACKAGE_PATHS[-1], ".", "data must be verified before the library")

    def test_archive_must_be_strictly_below_ten_million_bytes(self):
        archive = self.root / "example.crate"
        for size in [9_999_999, 10_000_000, 10_000_001]:
            with self.subTest(size=size):
                with archive.open("wb") as target:
                    target.truncate(size)
                if size < 10_000_000:
                    self.assertEqual(packages.check_size(archive), size)
                else:
                    with self.assertRaisesRegex(ValueError, "must be below"):
                        packages.check_size(archive)

    def archive(self, members):
        path = self.root / "example-0.1.0.crate"
        with tarfile.open(path, "w:gz") as archive:
            for name, content in members:
                member = tarfile.TarInfo(name)
                member.size = len(content)
                archive.addfile(member, io.BytesIO(content))
        return path

    def test_extracts_packaged_manifest_and_payload(self):
        archive = self.archive([
            ("example-0.1.0/Cargo.toml", b'[package]\nname = "example"\n'),
            ("example-0.1.0/assets/model.ins", b"original payload"),
        ])
        extracted = packages.extract_package(archive, self.root / "extracted", "example", "0.1.0")
        self.assertEqual((extracted / "assets/model.ins").read_bytes(), b"original payload")

    def test_rejects_another_package_root(self):
        archive = self.archive([("other-0.1.0/Cargo.toml", b"manifest")])
        with self.assertRaisesRegex(ValueError, "unexpected archive layout"):
            packages.extract_package(archive, self.root / "extracted", "example", "0.1.0")

    def test_rejects_missing_manifest(self):
        archive = self.archive([("example-0.1.0/assets/model.ins", b"payload")])
        with self.assertRaisesRegex(ValueError, "missing packaged Cargo.toml"):
            packages.extract_package(archive, self.root / "extracted", "example", "0.1.0")

    def test_cargo_resolves_dependency_from_the_extracted_archive(self):
        archive = self.archive([
            ("example-0.1.0/Cargo.toml", b'[package]\nname="example"\nversion="0.1.0"\nedition="2021"'),
            ("example-0.1.0/src/lib.rs", b'pub const RESOURCE: u8 = 7;'),
        ])
        # Spaces and Unicode must survive the TOML override and Cargo's CLI.
        data = packages.extract_package(archive, self.root / "extracted é", "example", "0.1.0")
        consumer = self.root / "consumer"
        (consumer / "src").mkdir(parents=True)
        (consumer / "src/lib.rs").write_text("pub use example::RESOURCE;")
        (consumer / "Cargo.toml").write_text(
            '[package]\nname="consumer"\nversion="0.1.0"\nedition="2021"\n'
            '[dependencies]\nexample="=0.1.0"\n'
        )
        path_override = packages.patch_arguments({"example": data})
        subprocess.run(["cargo", "generate-lockfile", "--offline", *path_override],
                       cwd=consumer, capture_output=True, check=True)
        metadata = subprocess.check_output(
            ["cargo", "metadata", "--locked", "--offline", "--format-version", "1", *path_override],
            cwd=consumer,
        )
        resolved = next(item for item in json.loads(metadata)["packages"] if item["name"] == "example")
        self.assertEqual(Path(resolved["manifest_path"]).resolve(), (data / "Cargo.toml").resolve())


if __name__ == "__main__":
    unittest.main()
