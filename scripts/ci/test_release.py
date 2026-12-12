"""Tests for the version gate that precedes registry publication."""

import importlib.util
import json
import shutil
import sys
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

spec = importlib.util.spec_from_file_location(
    "check_release", Path(__file__).with_name("check-release.py")
)
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)


class ReleaseVersionTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        (self.root / "src-python").mkdir()
        (self.root / "data/core").mkdir(parents=True)
        (self.root / "data/ai-stitch-video").mkdir()
        (self.root / "data/enhancement").mkdir()
        (self.root / "data/underwater-model-a").mkdir()
        (self.root / "data/underwater-model-b").mkdir()
        (self.root / "data/underwater-resources").mkdir()
        self.manifests = [
            "Cargo.toml", "data/core/Cargo.toml", "data/enhancement/Cargo.toml",
            "data/ai-stitch-video/Cargo.toml",
            "data/underwater-model-a/Cargo.toml",
            "data/underwater-model-b/Cargo.toml",
            "data/underwater-resources/Cargo.toml",
            "src-python/Cargo.toml",
        ]
        for name, path in {**release.PUBLISHED_CRATES, "insta360-rs-python": "src-python"}.items():
            (self.root / path / "Cargo.toml").write_text(
                f'[package]\nname = "{name}"\nversion.workspace = true\n'
            )
        with (self.root / "Cargo.toml").open("a") as manifest:
            paths = list(release.PUBLISHED_CRATES.values())
            manifest.write(
                f'[workspace]\nmembers = {json.dumps(paths + ["src-python"])}\n'
                f'default-members = {json.dumps(paths)}\n'
            )
            manifest.write('[workspace.package]\nversion = "1.2.3"\n[workspace.dependencies]\n')
            for name, path in {"insta360-rs": ".", **release.DATA_CRATES}.items():
                manifest.write(f'{name} = {{ version = "=1.2.3", path = "{path}" }}\n')
            manifest.write('[dependencies]\n')
            for name in release.DATA_CRATES:
                manifest.write(f'{name}.workspace = true\n')
        with (self.root / "src-python/Cargo.toml").open("a") as manifest:
            manifest.write('publish = false\n[dependencies]\ninsta360-rs.workspace = true\n')
        (self.root / "src-python/pyproject.toml").write_text(
            '[project]\ndynamic = ["version", "authors"]\n'
        )

    def test_matching_versions_are_accepted(self):
        self.assertEqual(release.validate("v1.2.3", self.root), "1.2.3")

    def test_workspace_cannot_publish_or_skip_unverified_packages(self):
        manifest = self.root / "Cargo.toml"
        original = manifest.read_text()
        for field in ("members", "default-members"):
            paths = list(release.PUBLISHED_CRATES.values())
            if field == "members":
                paths.append("src-python")
            for replacement in (paths + ["unverified"], paths[1:], paths + [paths[0]]):
                with self.subTest(field=field, replacement=replacement):
                    manifest.write_text(original.replace(
                        f'\n{field} = {json.dumps(paths)}\n',
                        f'\n{field} = {json.dumps(replacement)}\n',
                    ))
                    with self.assertRaisesRegex(ValueError, "verified package inventory"):
                        release.validate("v1.2.3", self.root)
        manifest.write_text(original.replace('[workspace]\n', '[workspace]\nexclude = ["data/core"]\n'))
        with self.assertRaisesRegex(ValueError, "workspace.exclude"):
            release.validate("v1.2.3", self.root)

    def test_every_verified_package_must_keep_its_published_identity(self):
        for name, path in {**release.PUBLISHED_CRATES, "insta360-rs-python": "src-python"}.items():
            manifest = self.root / path / "Cargo.toml"
            original = manifest.read_text()
            with self.subTest(package=name):
                manifest.write_text(original.replace(f'name = "{name}"', 'name = "different-package"'))
                with self.assertRaisesRegex(ValueError, "must declare package name"):
                    release.validate("v1.2.3", self.root)
            manifest.write_text(original)

    def test_data_and_library_crates_cannot_disable_registry_publication(self):
        for name, path in release.PUBLISHED_CRATES.items():
            manifest = self.root / path / "Cargo.toml"
            original = manifest.read_text()
            for publish in ('false', '[]', '["private-registry"]'):
                with self.subTest(package=name, publish=publish):
                    manifest.write_text(original.replace('[package]\n', f'[package]\npublish = {publish}\n'))
                    with self.assertRaisesRegex(ValueError, "allow publication to crates.io"):
                        release.validate("v1.2.3", self.root)
            manifest.write_text(original)

    def test_workspace_version_must_match_tag(self):
        manifest = self.root / "Cargo.toml"
        manifest.write_text(manifest.read_text().replace('version = "1.2.3"', 'version = "1.2.4"'))
        with self.assertRaisesRegex(ValueError, "found 1.2.4"):
            release.validate("v1.2.3", self.root)

    def test_each_manifest_must_inherit_version(self):
        for relative in self.manifests:
            with self.subTest(manifest=relative):
                manifest = self.root / relative
                original = manifest.read_text()
                manifest.write_text(original.replace('version.workspace = true', 'version = "1.2.3"'))
                with self.assertRaisesRegex(ValueError, "must inherit workspace.package.version"):
                    release.validate("v1.2.3", self.root)
                manifest.write_text(original)

    def test_python_version_must_be_dynamic(self):
        manifest = self.root / "src-python/pyproject.toml"
        for content in ['version = "1.2.3"', 'dynamic = ["authors"]', 'version = "1.2.3"\ndynamic = ["version"]']:
            with self.subTest(content=content):
                manifest.write_text('[project]\n' + content + '\n')
                with self.assertRaisesRegex(ValueError, "derive its version dynamically"):
                    release.validate("v1.2.3", self.root)

    def test_python_crate_cannot_be_published_to_crates_io(self):
        manifest = self.root / "src-python/Cargo.toml"
        manifest.write_text(manifest.read_text().replace('publish = false', 'publish = true'))
        with self.assertRaisesRegex(ValueError, "publish = false"):
            release.validate("v1.2.3", self.root)

    def test_each_data_dependency_must_be_exactly_pinned(self):
        manifest = self.root / "Cargo.toml"
        original = manifest.read_text()
        for name in ["insta360-rs", *release.DATA_CRATES]:
            for version in ["1.2.3", "^1.2.3", "=1.2.4"]:
                with self.subTest(dependency=name, version=version):
                    manifest.write_text(original.replace(
                        f'{name} = {{ version = "=1.2.3"',
                        f'{name} = {{ version = "{version}"',
                    ))
                    with self.assertRaisesRegex(ValueError, "must pin"):
                        release.validate("v1.2.3", self.root)
        manifest.write_text(original)

    def test_each_data_dependency_must_use_the_expected_local_path(self):
        manifest = self.root / "Cargo.toml"
        original = manifest.read_text()
        for name, path in {"insta360-rs": ".", **release.DATA_CRATES}.items():
            with self.subTest(dependency=name):
                manifest.write_text(original.replace(f'path = "{path}"', 'path = "elsewhere"'))
                with self.assertRaisesRegex(ValueError, "must resolve"):
                    release.validate("v1.2.3", self.root)
        manifest.write_text(original)

    def test_dependencies_cannot_override_workspace_pins(self):
        for relative, names in [("Cargo.toml", release.DATA_CRATES), ("src-python/Cargo.toml", ["insta360-rs"])]:
            manifest = self.root / relative
            original = manifest.read_text()
            for name in names:
                with self.subTest(manifest=relative, dependency=name):
                    manifest.write_text(original.replace(
                        f'{name}.workspace = true', f'{name} = {{ version = "1.2.3" }}'
                    ))
                    with self.assertRaisesRegex(ValueError, "must inherit workspace dependency"):
                        release.validate("v1.2.3", self.root)
            manifest.write_text(original)

    def test_invalid_tags_never_reach_publication(self):
        for tag in ["", "1.2.3", "v1.2", "v01.2.3", "v1.2.3rc1", "v1.2.3-rc.1", "v1.2.3+build"]:
            with self.subTest(tag=tag):
                with self.assertRaisesRegex(ValueError, "vMAJOR.MINOR.PATCH"):
                    release.validate(tag, self.root)

    def git(self, *args):
        return subprocess.run(
            [
                "git", "-c", "user.name=Release tests", "-c", "user.email=tests@example.test",
                "-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false",
                "-c", f"core.hooksPath={self.root / 'empty-hooks'}", *args,
            ],
            cwd=self.root, check=True, capture_output=True, text=True, timeout=10,
        ).stdout.strip()

    def initialize_git(self):
        self.git("init", "-b", "master")
        self.git("add", ".")
        self.git("commit", "-m", "Initial release")

    def test_matching_tag_accepts_lightweight_and_annotated_tags(self):
        self.initialize_git()
        for args in [("v1.2.3",), ("-a", "v1.2.3", "-m", "Release 1.2.3")]:
            with self.subTest(args=args):
                self.git("tag", *args)
                self.assertEqual(release.matching_tag(self.root), "v1.2.3")
                self.git("tag", "-d", "v1.2.3")

    def test_missing_or_different_version_tag_does_not_release(self):
        self.initialize_git()
        self.assertIsNone(release.matching_tag(self.root))
        self.git("tag", "v9.9.9")
        self.git("tag", "v1.2.3-rc.1")
        self.assertIsNone(release.matching_tag(self.root))
        self.git("tag", "v1.2.3")
        self.assertEqual(release.matching_tag(self.root), "v1.2.3")

    def test_matching_version_on_another_commit_does_not_release(self):
        self.initialize_git()
        self.git("tag", "-a", "v1.2.3", "-m", "Original release")
        self.git("commit", "--allow-empty", "-m", "Another commit")
        self.assertIsNone(release.matching_tag(self.root))

    def test_matching_branch_name_cannot_substitute_for_a_tag(self):
        self.initialize_git()
        self.git("branch", "v1.2.3")
        self.assertIsNone(release.matching_tag(self.root))

    def test_matching_tag_validates_pins_even_before_tag_exists(self):
        self.initialize_git()
        manifest = self.root / "Cargo.toml"
        manifest.write_text(manifest.read_text().replace('version = "=1.2.3"', 'version = "=1.2.4"'))
        with self.assertRaisesRegex(ValueError, "must pin"):
            release.matching_tag(self.root)

    def test_matching_tag_does_not_hide_git_failures(self):
        with self.assertRaises(subprocess.CalledProcessError):
            release.matching_tag(self.root)

    def cli(self, *options, env=None):
        script = self.root / "scripts/ci/check-release.py"
        script.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(release.__file__, script)
        return subprocess.run(
            [sys.executable, str(script), *options], cwd=self.root,
            env={**os.environ, **(env or {})}, capture_output=True, text=True, timeout=15,
        )

    def test_matching_tag_cli_stdout_is_only_the_tag_or_empty(self):
        self.initialize_git()
        for expected in ("", "v1.2.3\n"):
            with self.subTest(expected=expected):
                if expected:
                    self.git("tag", "v1.2.3")
                result = self.cli("--matching-tag")
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout, expected)

    def test_default_and_positional_tag_cli_behavior_is_retained(self):
        for args in ([], ["v1.2.3"]):
            with self.subTest(args=args):
                result = self.cli(*args, env={"GITHUB_REF_NAME": "v1.2.3"})
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("Validated release 1.2.3 for crates.io and PyPI", result.stdout)

    def test_ci_gate_requires_tag_ref_and_validates_recorded_tag(self):
        environment = {
            "GITHUB_REF_TYPE": "tag", "GITHUB_REF_NAME": "v1.2.3",
            "GITHUB_REPOSITORY": "OpenSpeleo/insta360-rs",
        }
        for field, value, error in [
            ("GITHUB_REF_TYPE", "branch", "tag ref"),
            ("GITHUB_REF_NAME", "v1.2.4", "found 1.2.3"),
            ("GITHUB_REPOSITORY", "", "GITHUB_REPOSITORY"),
            ("GITHUB_REPOSITORY", "owner/repo/elsewhere", "GITHUB_REPOSITORY"),
        ]:
            with self.subTest(field=field, value=value):
                result = self.cli("--ci-run-id", "123", "--ci-run-attempt", "2",
                                  env={**environment, field: value})
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(error, result.stderr)
                self.assertEqual(result.stdout, "")

    def test_cli_rejects_incomplete_conflicting_or_nondecimal_ci_inputs(self):
        invalid = [
            ["--ci-run-id", "123"], ["--ci-run-attempt", "1"],
            ["--matching-tag", "v1.2.3"],
            ["--matching-tag", "--ci-run-id", "123", "--ci-run-attempt", "1"],
            ["v1.2.3", "--ci-run-id", "123", "--ci-run-attempt", "1"],
        ]
        for bad in ["0", "-1", "+1", "01", "1.0", "1e3", " 1", "1 ", "１２", ""]:
            invalid.append(["--ci-run-id", bad, "--ci-run-attempt", "1"])
            invalid.append(["--ci-run-id", "123", "--ci-run-attempt", bad])
        for args in invalid:
            with self.subTest(args=args):
                result = self.cli(*args)
                self.assertEqual(result.returncode, 2)
                self.assertIn("error:", result.stderr)


class CIReleaseGateTests(unittest.TestCase):
    repository = "OpenSpeleo/insta360-rs"
    head = "a" * 40

    def run_payload(self, **changes):
        return {
            "id": 123, "run_attempt": 2,
            "repository": {"full_name": self.repository},
            "head_repository": {"full_name": self.repository},
            "path": ".github/workflows/ci.yml", "event": "push", "head_branch": "master",
            "head_sha": self.head, "status": "completed", "conclusion": "success",
            **changes,
        }

    def check(self, payload):
        return release.ci_run_succeeded(payload, self.repository, 123, 2, self.head)

    def test_successful_master_push_and_manual_branch_or_tag_ci_are_accepted(self):
        self.assertTrue(self.check(self.run_payload()))
        for branch in ["master", "feature", "v1.2.3"]:
            with self.subTest(branch=branch):
                self.assertTrue(self.check(self.run_payload(
                    event="workflow_dispatch", head_branch=branch,
                )))

    def test_ci_identity_commit_event_and_attempt_are_checked(self):
        changes = [
            {"id": 124}, {"id": "123"}, {"id": True},
            {"run_attempt": 1}, {"run_attempt": 3}, {"run_attempt": "2"},
            {"repository": {"full_name": "attacker/insta360-rs"}},
            {"head_repository": {"full_name": "attacker/insta360-rs"}},
            {"repository": None}, {"head_repository": {}},
            {"path": ".github/workflows/release.yml"},
            {"event": "pull_request"}, {"event": "workflow_call"},
            {"event": "workflow_run"}, {"event": "push", "head_branch": "feature"},
            {"head_sha": "b" * 40},
        ]
        for change in changes:
            with self.subTest(change=change):
                with self.assertRaises(ValueError):
                    self.check(self.run_payload(**change))

    def test_terminal_failure_or_incomplete_success_never_authorizes_release(self):
        for conclusion in [None, "failure", "cancelled", "timed_out", "skipped", "neutral", "action_required"]:
            with self.subTest(conclusion=conclusion):
                with self.assertRaisesRegex(ValueError, "did not succeed"):
                    self.check(self.run_payload(conclusion=conclusion))
        with self.assertRaisesRegex(ValueError, "unexpected conclusion"):
            self.check(self.run_payload(status="in_progress"))

    def test_missing_or_invalid_api_fields_fail_closed(self):
        for payload in [None, [], {}, self.run_payload(status="unknown")]:
            with self.subTest(payload=payload):
                with self.assertRaises(ValueError):
                    self.check(payload)
        for field in self.run_payload():
            with self.subTest(missing_field=field):
                payload = self.run_payload()
                del payload[field]
                with self.assertRaises(ValueError):
                    self.check(payload)

    def test_every_pending_status_waits(self):
        for status in ["queued", "in_progress", "waiting", "pending", "requested"]:
            with self.subTest(status=status):
                self.assertFalse(self.check(self.run_payload(status=status, conclusion=None)))

    def test_expired_deadline_rejects_release(self):
        with self.assertRaisesRegex(ValueError, "Timed out"):
            release.wait_for_ci(self.repository, 123, 2, self.head, timeout=0)


def check_active_ci_run():
    repository = os.environ["GITHUB_REPOSITORY"]
    run_id = int(os.environ["GITHUB_RUN_ID"])
    attempt = int(os.environ["GITHUB_RUN_ATTEMPT"])
    run = release.read_ci_run(repository, run_id, 30)
    if release.ci_run_succeeded(run, repository, run_id, attempt, os.environ["GITHUB_SHA"]):
        raise AssertionError("The active CI job must finish before release can proceed")


if __name__ == "__main__":
    if sys.argv[1:] == ["--check-active-ci-run"]:
        check_active_ci_run()
    else:
        unittest.main()
