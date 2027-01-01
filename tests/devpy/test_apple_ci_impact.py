import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from scripts import apple_ci_impact as impact


OLD = b"0.13.2-rc.42"
NEW = b"0.13.2-rc.43"
MANIFEST = b'''[package]
name = "phoenix_ide"
version = "0.13.2-rc.42"

[dependencies]
example = "1"
'''
LOCK = b'''version = 4

[[package]]
name = "example"
version = "1.0.0"

[[package]]
name = "phoenix_ide"
version = "0.13.2-rc.42"
dependencies = ["example"]
'''
RUST = {"native-launchd", "bash-launch"}


class AppleImpactGitTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.repo = Path(temp.name)
        self.git("init", "-q", "--object-format=sha1")
        self.git("config", "user.name", "Apple CI fixture")
        self.git("config", "user.email", "apple-ci@example.invalid")
        self.git("config", "core.fileMode", "true")
        self.git("config", "core.autocrlf", "false")
        self.git("config", "core.hooksPath", "/dev/null")
        self.git("config", "commit.gpgSign", "false")
        self.write(impact.MANIFEST, MANIFEST)
        self.write(impact.LOCKFILE, LOCK)
        self.base = self.commit()

    def git(self, *args, input=None):
        return subprocess.run(
            ["git", *args], cwd=self.repo, check=True, capture_output=True, input=input,
        ).stdout.strip().decode()

    def write(self, path, content=b"fixture\n"):
        destination = self.repo / path
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_bytes(content)
        return destination

    def commit(self):
        self.git("add", "-A")
        self.git("commit", "-qm", "Fixture", "--allow-empty")
        return self.git("rev-parse", "HEAD")

    def test_shared_rust_and_direct_bash_differ_in_premerge_advice_not_main_coverage(self):
        self.write("crates/phoenix-ide/src/slack_gateway/slack/envelope.rs", b"Slack parser")
        shared = self.commit()
        result = impact.compare(self.base, shared, cwd=self.repo)
        self.assertEqual(result.suites, RUST)
        self.assertEqual(result.premerge_suites, set())
        self.write("crates/phoenix-tools/src/bash.rs", b"Bash launch")
        result = impact.compare(shared, self.commit(), cwd=self.repo)
        self.assertEqual(result.suites, RUST)
        self.assertEqual(result.premerge_suites, {"bash-launch"})

    def test_launchd_crate_recommends_real_restart_not_just_app_packaging(self):
        self.write("crates/phoenix-launchd/src/restart.rs")
        result = impact.compare(self.base, self.commit(), cwd=self.repo)
        self.assertEqual(result.suites, {"macos-app", *RUST})
        self.assertEqual(result.premerge_suites, {"macos-app", "native-launchd"})

    def test_gmail_desktop_recommends_only_its_native_suite(self):
        for filename in ("gmail_desktop.rs", "gmail_desktop/macos_acl.rs"):
            with self.subTest(filename=filename):
                before = self.git("rev-parse", "HEAD")
                self.write(f"crates/phoenix-mcp/src/{filename}")
                result = impact.compare(before, self.commit(), cwd=self.repo)
                self.assertEqual(result.suites, RUST)
                self.assertEqual(result.premerge_suites, {"native-launchd"})

    def test_suite_scopes_and_transitive_inputs(self):
        cases = {
            "macos/Phoenix/Phoenix/ServerManager.swift": {"macos-app"},
            "macos/Phoenix/scripts/package-sidecar.sh": {"macos-app"},
            "crates/phoenix-ide/src/api/deployment.rs": {"macos-app", *RUST},
            "crates/phoenix-ide/src/api/dictation/mlx.py": {"macos-app", *RUST},
            "crates/phoenix-launchd/src/installed.rs": {"macos-app", *RUST},
            "crates/phoenix-core/src/process_identity.rs": RUST,
            "crates/phoenix-tools/src/bash/launch_protocol.rs": RUST,
            "crates/phoenix-db/src/migrations/native_close_source_fence.sql": RUST,
            "crates/phoenix-mcp/src/lib.rs": RUST,
            "crates/phoenix-tools/Cargo.toml": {"ios", *RUST},
            "rust-toolchain.toml": {"ios", *RUST},
            ".cargo/config.toml": {"ios", *RUST},
            "clippy.toml": {"native-launchd"},
            "scripts/qa/ember-event-eval/cases.json": {"bash-launch"},
            "dev.py": {"helper", "macos-app"},
            "scripts/launchd_deploy_helper.py": {"helper", "macos-app"},
            "scripts/systemd_deploy_helper.py": {"macos-app"},
            "tests/integration/qualify_release_helper.py": {"helper", "macos-app"},
            "tests/integration/launchd_deploy_harness.py": {"native-launchd", "macos-app"},
            "scripts/incident_stapler_controller.py": {"macos-app"},
            "scripts/check-signed-helper.cjs": {"macos-app"},
            "scripts/test-check-signed-helper.cjs": {"macos-app"},
            "scripts/verify-published-release.sh": {"macos-app"},
            "scripts/test-verify-published-release.sh": {"macos-app"},
            "scripts/sign-notarize-browser-cli.sh": {"macos-app"},
            "crates/phoenix-ide/build.rs": {"macos-app", *RUST},
            "crates/phoenix-ide/src/lib.rs": {"macos-app", *RUST},
            ".github/workflows/apple-main-suite.yml": impact.ALL_SUITES,
            "ios/PhoenixMobile/project.yml": {"ios"},
            "crates/phoenix-markdown/src/lib.rs": {"ios"},
            "crates/phoenix-markdown-ffi/include/phoenix_markdown.h": {"ios"},
            "crates/phoenix-markdown/tests/parity.json": {"ios"},
            "ui/src/fixtures/assistantFinalization/acl-reply.md": {"ios"},
            "scripts/ios_capture_skips.sh": {"ios"},
            ".github/workflows/ios-testflight.yml": {"ios"},
            ".github/workflows/ios.yml": {"ios"},
            ".github/workflows/macos-app.yml": {"macos-app", "native-launchd"},
            ".github/workflows/bash-launch.yml": {"bash-launch"},
            ".github/workflows/ci.yml": {"helper"},
            ".github/workflows/release-helper.yml": {"helper"},
            ".github/workflows/apple-advice.yml": set(),
            "scripts/apple_ci_impact.py": impact.ALL_SUITES,
            "docs/development.md": set(),
            "specs/bash/requirements.md": set(),
            "tasks/example.md": set(),
            "ui/src/pages/ConversationPage.tsx": set(),
            "crates/phoenix-drive-turn/src/main.rs": set(),
            "tests/devpy/test_systemd_vm_harness.py": set(),
            "new-workflow.yml": impact.ALL_SUITES,
        }
        previous = self.base
        for path, expected in cases.items():
            with self.subTest(path=path):
                self.write(path)
                head = self.commit()
                result = impact.compare(previous, head, cwd=self.repo)
                self.assertTrue(result.complete)
                self.assertFalse(result.version_only)
                self.assertEqual(expected, result.suites)
                self.assertEqual(expected, result.reasons.keys())
                self.assertTrue(all(result.reasons.values()))
                previous = head

    def test_private_control_pin_is_bash_only_even_when_disabled_or_deleted(self):
        path = self.write(impact.BASH_CONTROL_PIN_PATH, b"a" * 40 + b"\n")
        previous = self.commit()
        for value in (b"b" * 40 + b"\n", b"", b"malformed\n", None):
            with self.subTest(value=value):
                if value is None:
                    path.unlink()
                else:
                    path.write_bytes(value)
                head = self.commit()
                result = impact.compare(previous, head, cwd=self.repo)
                self.assertTrue(result.complete)
                self.assertEqual(result.suites, {"bash-launch"})
                self.assertEqual(result.premerge_suites, {"bash-launch"})
                previous = head

    def test_private_control_pin_does_not_mask_other_impact(self):
        cases = (
            (("ios/PhoenixMobile/example.swift",), {"bash-launch", "ios"}),
            ((".github/workflows/release-helper.yml",), {"bash-launch", "helper"}),
            ((".github/workflows/macos-app.yml",), {"bash-launch", "macos-app", "native-launchd"}),
            (("scripts/apple_ci_main.py",), impact.ALL_SUITES),
            (("scripts/apple_ci_impact.py",), impact.ALL_SUITES),
        )
        for paths, expected in cases:
            with self.subTest(paths=paths):
                self.git("reset", "--hard", self.base)
                self.write(impact.BASH_CONTROL_PIN_PATH, b"a" * 40)
                for path in paths:
                    self.write(path)
                result = impact.compare(self.base, self.commit(), cwd=self.repo)
                self.assertEqual(result.suites, expected)
        self.git("reset", "--hard", self.base)
        self.write(impact.MANIFEST, MANIFEST.replace(OLD, NEW))
        self.write(impact.LOCKFILE, LOCK.replace(OLD, NEW))
        self.write(impact.BASH_CONTROL_PIN_PATH, b"a" * 40)
        self.assertFalse(impact.compare(self.base, self.commit(), cwd=self.repo).version_only)

    def test_exact_version_pair(self):
        self.write(impact.MANIFEST, MANIFEST.replace(OLD, NEW))
        self.write(impact.LOCKFILE, LOCK.replace(OLD, NEW))
        head = self.commit()
        result = impact.compare(self.base, head, cwd=self.repo)
        self.assertTrue(result.complete)
        self.assertTrue(result.version_only)
        self.assertEqual({"macos-app"}, result.suites)
        self.assertTrue(impact.compare(head, self.base, cwd=self.repo).version_only)

    def test_near_version_pairs_are_not_exempt(self):
        versioned_manifest = MANIFEST.replace(OLD, NEW)
        versioned_lock = LOCK.replace(OLD, NEW)
        cases = {
            "manifest dependency": (versioned_manifest.replace(b'"1"', b'"2"'), versioned_lock),
            "lock dependency": (versioned_manifest, versioned_lock.replace(b'"1.0.0"', b'"1.0.1"')),
            "lock-only": (MANIFEST, versioned_lock),
            "manifest-only": (versioned_manifest, LOCK),
            "versions disagree": (versioned_manifest, LOCK.replace(OLD, b"0.14.0")),
            "byte change": (versioned_manifest + b"\n", versioned_lock),
            "invalid TOML": (versioned_manifest + b"garbage\n", versioned_lock),
            "duplicate entry": (versioned_manifest, versioned_lock + b'''
[[package]]
name = "phoenix_ide"
version = "0.13.2-rc.43"
'''),
        }
        for name, (manifest, lock) in cases.items():
            with self.subTest(name=name):
                self.write(impact.MANIFEST, manifest)
                self.write(impact.LOCKFILE, lock)
                result = impact.compare(self.base, self.commit(), cwd=self.repo)
                self.assertTrue(result.complete)
                self.assertFalse(result.version_only)
                self.assertEqual({"macos-app", "ios", *RUST}, result.suites)

    def test_pair_with_mode_change_or_extra_path_is_not_exempt(self):
        manifest = self.write(impact.MANIFEST, MANIFEST.replace(OLD, NEW))
        self.write(impact.LOCKFILE, LOCK.replace(OLD, NEW))
        manifest.chmod(0o755)
        self.assertFalse(impact.compare(self.base, self.commit(), cwd=self.repo).version_only)
        manifest.chmod(0o644)
        self.write("docs/notes.md")
        self.assertFalse(impact.compare(self.base, self.commit(), cwd=self.repo).version_only)

    def test_pair_with_an_explicit_empty_tree_is_not_exempt(self):
        self.write(impact.MANIFEST, MANIFEST.replace(OLD, NEW))
        self.write(impact.LOCKFILE, LOCK.replace(OLD, NEW))
        pair = self.commit()
        empty = self.git("mktree", input=b"")
        entries = self.git("ls-tree", pair) + f"\n040000 tree {empty}\textra\n"
        tree = self.git("mktree", input=entries.encode())
        head = self.git("commit-tree", tree, "-p", pair, "-m", "Add an explicit empty tree")
        result = impact.compare(self.base, head, cwd=self.repo)
        self.assertTrue(result.complete)
        self.assertFalse(result.version_only)
        self.assertEqual(impact.ALL_SUITES, result.suites)

    def test_version_text_in_a_toml_string_is_not_the_server_version(self):
        fake = b'example = """\nversion = "' + OLD + b'"\n"""\n'
        self.write(impact.MANIFEST, fake + MANIFEST)
        base = self.commit()
        self.write(impact.MANIFEST, fake.replace(OLD, NEW) + MANIFEST)
        self.write(impact.LOCKFILE, LOCK.replace(OLD, NEW))
        self.assertFalse(impact.compare(base, self.commit(), cwd=self.repo).version_only)

    def test_move_and_delete_cover_both_trees_and_keep_unusual_names_intact(self):
        old = self.write("ios/PhoenixMobile/Namé\t\nFixture.swift")
        deleted = self.write("scripts/launchd_deploy_helper.py")
        base = self.commit()
        destination = self.repo / "macos/Phoenix/Moved.swift"
        destination.parent.mkdir(parents=True)
        old.rename(destination)
        deleted.unlink()
        head = self.commit()
        self.git("config", "diff.renames", "true")
        result = impact.compare(base, head, cwd=self.repo)
        self.assertTrue(result.complete)
        self.assertEqual({"ios", "macos-app", "helper"}, result.suites)

    def test_deleting_the_embedded_ui_directory_placeholder_selects_both_rust_builds(self):
        placeholder = self.write("ui/dist/.gitkeep", b"")
        base = self.commit()
        placeholder.unlink()
        result = impact.compare(base, self.commit(), cwd=self.repo)
        self.assertTrue(result.complete)
        self.assertEqual(RUST, result.suites)

    def test_large_diff_reads_past_the_first_thousand_paths(self):
        for index in range(1100):
            self.write(f"docs/mass-edit/{index:04}.md")
        self.write("ios/PhoenixMobile/project.yml")
        self.assertEqual({"ios"}, impact.compare(self.base, self.commit(), cwd=self.repo).suites)

    def test_reads_exact_trees_even_from_a_subdir_on_a_different_checkout(self):
        self.write("ios/PhoenixMobile/project.yml")
        ios = self.commit()
        self.git("checkout", "-q", "--detach", self.base)
        self.write("macos/Phoenix/Package.swift")
        macos = self.commit()
        self.git("config", "diff.relative", "true")
        self.write("dev.py")  # An uncommitted change cannot influence selection.
        cwd = self.repo / "macos/Phoenix"
        self.assertEqual({"ios", "macos-app"}, impact.compare(macos, ios, cwd=cwd).suites)
        self.assertEqual(set(), impact.compare(ios, ios, cwd=cwd).suites)

    def test_bare_repository_requires_no_checkout(self):
        self.write("ios/PhoenixMobile/project.yml")
        head = self.commit()
        self.git("clone", "-q", "--bare", ".", "evidence.git")
        result = impact.compare(self.base, head, cwd=self.repo / "evidence.git")
        self.assertTrue(result.complete)
        self.assertEqual({"ios"}, result.suites)

    def test_missing_non_commit_and_mutable_endpoints_fail_open_for_all_suites(self):
        blob = self.git("rev-parse", f"HEAD:{impact.LOCKFILE}")
        for base in ("0" * 40, "f" * 40, "HEAD", self.base[:12], blob, "--all"):
            with self.subTest(base=base):
                result = impact.compare(base, self.base, cwd=self.repo)
                self.assertFalse(result.complete)
                self.assertFalse(result.version_only)
                self.assertEqual(impact.ALL_SUITES, result.suites)
                self.assertEqual(impact.ALL_SUITES, result.reasons.keys())

    def test_missing_tree_is_incomplete_even_if_both_commit_objects_exist(self):
        self.write("docs/notes.md")
        head = self.commit()
        tree = self.git("rev-parse", "HEAD^{tree}")
        (self.repo / ".git/objects" / tree[:2] / tree[2:]).unlink()
        result = impact.compare(self.base, head, cwd=self.repo)
        self.assertFalse(result.complete)
        self.assertEqual(impact.ALL_SUITES, result.suites)

    def test_ignores_git_replace_objects(self):
        self.write("ios/PhoenixMobile/project.yml")
        head = self.commit()
        self.git("replace", head, self.base)
        self.assertEqual({"ios"}, impact.compare(self.base, head, cwd=self.repo).suites)

    def test_cli_prints_all_github_outputs_even_when_incomplete(self):
        self.write("ios/PhoenixMobile/project.yml")
        head = self.commit()
        for base, expected in (
            (self.base, (False, False, False, False, True, False, True)),
            ("f" * 40, (True, True, True, True, True, False, False)),
        ):
            with self.subTest(base=base):
                completed = subprocess.run(
                    [sys.executable, impact.__file__, base, head, "--cwd", str(self.repo), "--github-output"],
                    check=True, capture_output=True, text=True,
                )
                keys = ("macos_app", "native_launchd", "bash_launch", "helper", "ios", "version_only", "complete")
                self.assertEqual(
                    dict(zip(keys, (str(value).lower() for value in expected), strict=True)),
                    dict(line.split("=", 1) for line in completed.stdout.splitlines()),
                )


if __name__ == "__main__":
    unittest.main()
