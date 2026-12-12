"""Regression coverage for isolated source snapshots and project notice staging."""

import hashlib
import importlib.util
import io
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest
import zipfile
from pathlib import Path


SCRIPTS = Path(__file__).resolve().parents[2] / "src-python" / "scripts"


def load_script(name, directory=SCRIPTS):
    spec = importlib.util.spec_from_file_location(name, directory / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


licenses = load_script("stage-project-licenses")
runner = load_script("test")


class PythonPackagingTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)

    def test_vendor_chunks_reconstruct_the_original_identity(self):
        key = ("Studio/Contents/model.ins", hashlib.sha256(b"original bytes").hexdigest())
        runner.verify_original_parts({key: [(8,14,b" bytes"),(0,8,b"original")]})
        for parts in [
            [(0,8,b"original")],
            [(0,8,b"original"),(9,15,b" bytes")],
            [(0,8,b"original"),(7,13,b" bytes")],
            [(0,8,b"original"),(8,14,b" BYTES")],
        ]:
            with self.subTest(parts=parts):
                with self.assertRaises(RuntimeError):
                    runner.verify_original_parts({key:parts})

    def test_warm_target_rebuilds_changed_sdist_path_dependency(self):
        builder = load_script("build-sdist-wheel", Path(__file__).parent)
        workspace = SCRIPTS.parents[1]
        files = {
            "Cargo.toml": '[package]\nname="reader"\nversion="0.1.0"\nedition="2021"\n'
                          '[dependencies]\nsdk={path="sdk"}\n[workspace]\nmembers=["sdk"]\n',
            "sdk/Cargo.toml": '[package]\nname="sdk"\nversion="0.1.0"\nedition="2021"\n',
            "src/main.rs": 'fn main() { println!("{}", sdk::value()); }',
        }
        for value in (1, 2):
            files["sdk/src/lib.rs"] = f"pub fn value() -> u32 {{ {value} }}"
            package = self.root / f"revision-{value}.tar.gz"
            with tarfile.open(package, "w:gz") as archive:
                for name, source in files.items():
                    payload = source.encode()
                    member = tarfile.TarInfo(f"reader-0.1.0/{name}")
                    member.size = len(payload)
                    member.mtime = 1153704088  # Maturin's reproducible sdist timestamp.
                    archive.addfile(member, io.BytesIO(payload))
            destination = self.root / f"checkout-{value}"
            destination.mkdir()
            source = builder.unpack_sdist(package, destination)
            manifest = ["--manifest-path", str(source / "Cargo.toml")]
            subprocess.run(
                ["cargo", "generate-lockfile", "--offline", *manifest], cwd=workspace, check=True,
            )
            output = subprocess.check_output(
                ["cargo", "run", "--offline", "--locked", "--quiet", *manifest,
                 "--target-dir", str(self.root / "target")],
                cwd=workspace, text=True,
            )
            self.assertEqual(output.strip(), str(value))

    def package(self, name, declaration=True):
        package = self.root / name / "src-python"
        package.mkdir(parents=True)
        text = (
            '[project]\nname = "example"\n'
            'description = "Field recording by \u0141ukasz"\n'
            'license = "Apache-2.0"\n'
        )
        if declaration:
            text += 'license-files = [\n  "LICENSE.md",\n  "NOTICE.md",\n]\n'
        text += '\n[tool.other]\nlicense-files = ["unrelated.txt"]\n'
        (package / "pyproject.toml").write_text(text, encoding="utf-8")
        for name in ("LICENSE.md", "NOTICE.md"):
            (package / name).write_bytes(b"original project bytes\r\n" + name.encode())
            (package.parent / name).write_bytes(b"different workspace notice\n")
        return package

    def test_notice_bytes_and_unrelated_metadata_survive_all_staging_modes(self):
        for declaration in (False, True):
            for runtime in (False, True):
                with self.subTest(declaration=declaration, runtime=runtime):
                    package = self.package(f"{declaration}-{runtime}", declaration)
                    licenses.stage_project_licenses(package, runtime=runtime)
                    metadata = tomllib.loads(
                        (package / "pyproject.toml").read_text(encoding="utf-8")
                    )
                    patterns = ["python/insta360_rs/_licenses/project/*.md"]
                    if runtime:
                        patterns.extend([
                            "python/insta360_rs/_licenses/*.txt",
                            "python/insta360_rs/_licenses/mnn/**/*",
                        ])
                    self.assertEqual(metadata["project"]["license-files"], patterns)
                    self.assertEqual(metadata["project"]["license"], "Apache-2.0")
                    self.assertEqual(
                        metadata["project"]["description"], "Field recording by \u0141ukasz"
                    )
                    self.assertEqual(
                        metadata["tool"]["other"]["license-files"], ["unrelated.txt"]
                    )
                    for name in ("LICENSE.md", "NOTICE.md"):
                        copies = list(package.glob(patterns[0].replace("*.md", name)))
                        self.assertEqual(len(copies), 1)
                        self.assertEqual(copies[0].read_bytes(), (package / name).read_bytes())
                        self.assertEqual(
                            (package.parent / name).read_bytes(),
                            b"different workspace notice\n",
                        )

    def test_snapshot_preserves_checkout_and_omits_development_artifacts(self):
        package = self.package("checkout")
        workspace = package.parent
        original = (package / "pyproject.toml").read_bytes()
        manifest = tomllib.loads((SCRIPTS.parents[1] / "Cargo.toml").read_text())
        version = manifest["dependencies"]["mnn-src"]["version"]
        (workspace / "Cargo.toml").write_text(
            '[package]\nname="notice-test"\nversion="0.1.0"\nedition="2021"\n'
            f'[dependencies]\nmnn-src={{version="{version}",optional=true}}\n'
            '[features]\nunderwater-ai=["dep:mnn-src"]\nai-stitching=["dep:mnn-src"]\n'
        )
        (workspace / "src").mkdir()
        (workspace / "src/lib.rs").touch()
        subprocess.run(["cargo", "generate-lockfile"], cwd=workspace, check=True)
        for relative in (
            "data/core/assets/model.bin",
            "data/core/assets/_native.so",
        ):
            path = workspace / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"original workspace input")
        for relative in (
            ".git/config", "target/compiled", ".cache/download", "dist/wheel",
            "src-python/.venv/python", "src-python/tests/__pycache__/test.pyc",
            "src-python/.DS_Store",
            "src-python/python/insta360_rs/_native.abi3.so",
            "src-python/python/insta360_rs/_native.abi3t-darwin.so",
            "src-python/python/insta360_rs/_native.pyd",
        ):
            path = workspace / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"development artifact")
        staged = runner.stage_source(workspace, self.root / "staged")
        self.assertEqual((package / "pyproject.toml").read_bytes(), original)
        self.assertFalse((package / "python" / "insta360_rs" / "_licenses").exists())
        self.assertEqual(
            (staged.parent / "data/core/assets/model.bin").read_bytes(),
            b"original workspace input",
        )
        self.assertEqual(
            (staged.parent / "data/core/assets/_native.so").read_bytes(),
            b"original workspace input",
        )
        self.assertFalse(any(
            path.read_bytes() == b"development artifact"
            for path in staged.parent.rglob("*") if path.is_file()
        ))
        self.assertTrue((staged / "python/insta360_rs/_licenses/project/LICENSE.md").is_file())
        metadata = tomllib.loads((staged / "pyproject.toml").read_text(encoding="utf-8"))
        self.assertIn("python/insta360_rs/_licenses/*.txt", metadata["project"]["license-files"])
        source = load_script("stage-mnn-licenses").source_archive(workspace / "Cargo.toml")
        with tarfile.open(source, "r:xz") as archive:
            for filename in runner.MNN_NOTICES:
                original_name = filename.removeprefix("mnn/")
                if original_name == "MNN-LICENSE.txt":
                    original_name = "mnn/LICENSE.txt"
                self.assertEqual(
                    (staged / "python/insta360_rs/_licenses" / filename).read_bytes(),
                    archive.extractfile(original_name).read(),
                )

    def test_missing_project_license_fails_without_rewriting_metadata(self):
        package = self.package("invalid")
        original = '[project]\nname = "example"\n'
        (package / "pyproject.toml").write_text(original, encoding="utf-8")
        with self.assertRaisesRegex(RuntimeError, "license declaration"):
            licenses.stage_project_licenses(package)
        self.assertEqual((package / "pyproject.toml").read_text(encoding="utf-8"), original)


def check_shipped_notices(wheel):
    """Validate the repaired wheel and reject damaged copies of its contents."""
    validators = [runner.check_wheel]
    platform_tag = wheel.stem.rsplit("-", 1)[1]
    if platform_tag.startswith(("macosx_", "win_")):
        native = load_script("build-native-wheel", Path(__file__).parent)
        validators.append(lambda artifact: native.verify_archive(artifact, platform_tag))
    for validate in validators:
        validate(wheel)
    with zipfile.ZipFile(wheel) as original, tempfile.TemporaryDirectory() as directory:
        incomplete = Path(directory) / wheel.name

        def reject_change(member_name, reason, checks, replacement=None):
            with zipfile.ZipFile(incomplete, "w") as output:
                for member in original.infolist():
                    if member.filename == member_name:
                        if replacement is not None:
                            output.writestr(member_name, replacement)
                        continue
                    with original.open(member) as src, output.open(member.filename, "w") as dst:
                        shutil.copyfileobj(src, dst)
            for validate in checks:
                try:
                    validate(incomplete)
                except RuntimeError as error:
                    if reason not in str(error):
                        raise
                else:
                    raise AssertionError(f"Wheel verification accepted invalid {member_name}")

        for notice in runner.MNN_NOTICES:
            missing, = (name for name in original.namelist()
                        if ".dist-info/licenses/" in name and name.endswith("/" + notice))
            reject_change(missing, notice, validators)

        # Leave the filename intact and invalidate one embedded tag. For dual
        # wheels retain the other valid tag to catch any-match validation.
        for filename, pattern, replacement, reason in [
            ("WHEEL", rb"(?m)^Tag: cp\d+-", b"Tag: cp310-", "WHEEL tags"),
            ("METADATA", rb"(?m)^Requires-Python: >=3\.11", b"Requires-Python: >=3.10", "Python floor"),
        ]:
            member, = (n for n in original.namelist() if n.endswith(".dist-info/" + filename))
            changed, count = re.subn(pattern, replacement, original.read(member), count=1)
            if count != 1:
                raise AssertionError(f"Failed to modify {member}")
            reject_change(member, reason, [runner.check_wheel], changed)
    print(f"Verified metadata, ABI tags and all {len(runner.MNN_NOTICES)} MNN notices in {wheel.name}")


if __name__ == "__main__":
    if len(sys.argv) >= 3 and sys.argv[1] == "--wheel":
        for path in sys.argv[2:]:
            check_shipped_notices(Path(path))
    else:
        unittest.main()
