import os
import shutil
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path
from unittest.mock import patch

from scripts import plan_version_bump_pr as planner
from scripts.release_bump_diff import LOCKFILE, MANIFEST

ROOT = Path(__file__).resolve().parents[2]
GROUPS = {"rust", "clippy", "e2e", "devpy", "ui", "fast"}


class VersionBumpPRTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.repo = self.root / "repo"
        self.repo.mkdir()
        self.git("init", "-q", "--object-format=sha1")
        self.git("config", "user.name", "Fixture")
        self.git("config", "user.email", "fixture@example.invalid")
        self.git("config", "commit.gpgSign", "false")
        self.git("config", "core.hooksPath", "/dev/null")
        self.git("config", "core.fileMode", "true")
        self.git("config", "core.autocrlf", "false")
        self.write(MANIFEST, '[package]\nname = "phoenix_ide"\nversion = "0.13.2-rc.42"\n')
        self.write(LOCKFILE, 'version = 4\n\n[[package]]\nname = "phoenix_ide"\nversion = "0.13.2-rc.42"\n')
        for script in ("plan_version_bump_pr.py", "release_bump_diff.py", "release_version.py"):
            target = self.repo / "scripts" / script
            target.parent.mkdir(exist_ok=True)
            shutil.copyfile(ROOT / "scripts" / script, target)
        handler = (ROOT / "dev.py").read_text().split("\n", 1)[1]
        self.write("dev.py", f"#!{sys.executable}\n{handler}").chmod(0o755)
        self.write(".gitignore", "__pycache__/\n")
        self.set_base()

    def git(self, *args, cwd=None):
        return subprocess.run(["git", *args], cwd=cwd or self.repo, check=True, capture_output=True).stdout

    def sha(self, *args):
        return self.git(*args).decode().strip()

    def write(self, file, data):
        path = self.repo / file
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data.encode() if isinstance(data, str) else data)
        return path

    def commit(self):
        self.git("add", "-A")
        self.git("commit", "--allow-empty", "-qm", "Fixture")
        return self.sha("rev-parse", "HEAD")

    def set_base(self):
        self.base = self.commit()
        self.git("update-ref", "refs/remotes/origin/main", self.base)

    def merge_tree(self, *, head=None):
        head = head or self.commit()
        merge = self.sha("commit-tree", "HEAD^{tree}", "-p", self.base, "-p", head, "-m", "PR merge")
        self.git("checkout", "-q", "--detach", merge)
        return merge

    def edit(self, file, old, new):
        before = (self.repo / file).read_bytes()
        self.assertIn(old.encode(), before)
        self.write(file, before.replace(old.encode(), new.encode()))

    def bump(self, new="0.13.2-rc.43", old="0.13.2-rc.42"):
        for path in (MANIFEST, LOCKFILE):
            self.edit(path, old, new)

    def select(self, merge):
        return planner.select(self.repo, self.base, merge)[0]

    def test_real_bump_pairs_have_the_same_result_as_fixtures(self):
        for tag, source, previous in (
            ("0.13.2-rc.43", "c000dc43a2c6a2130854b5fd00002c72a037f1e3", "0.13.2-rc.42"),
            ("0.13.2-rc.41", "33465db3dbcb9511ff854cfc42bf535e60a906b7", "0.13.2-rc.40"),
        ):
            with self.subTest(tag=tag):
                try:
                    contents = [
                        (path, self.git("show", f"{source}^:{path}", cwd=ROOT), self.git("show", f"{source}:{path}", cwd=ROOT))
                        for path in (MANIFEST, LOCKFILE)
                    ]
                except subprocess.CalledProcessError:
                    self.skipTest("historical commit objects unavailable in shallow checkout")
                self.git("checkout", "-q", "--detach", self.base)
                for path, before, _ in contents:
                    self.write(path, before)
                self.set_base()
                for path, _, after in contents:
                    self.write(path, after)
                merge = self.merge_tree()
                with patch.object(planner, "_release_tags", return_value=[f"v{previous}"]):
                    mode, reason = planner.select(self.repo, self.base, merge)
                self.assertEqual(mode, planner.Plan.VERSION_ONLY)
                self.assertIn(tag, reason)

    def test_version_rules(self):
        for candidate, tags, expected in (
            ("0.13.2-rc.43", [], planner.Plan.VERSION_ONLY),
            ("0.13.2", ["v0.13.2-rc.98"], planner.Plan.VERSION_ONLY),
            ("0.13.2-rc.41", [], planner.Plan.FULL),
            ("0.13.2-rc.99", [], planner.Plan.FULL),
            ("0.13.99", [], planner.Plan.FULL),
            ("0.13.2-rc.43", ["v0.13.2-rc.43"], planner.Plan.FULL),
            ("0.13.2-rc.43", ["v0.13.2"], planner.Plan.FULL),
            ("0.13.2-rc.43", ["v0.13.2-rc.44\u00a0"], planner.Plan.FULL),
        ):
            with self.subTest(candidate=candidate, tags=tags):
                self.git("checkout", "-q", "--detach", self.base)
                self.bump(candidate)
                merge = self.merge_tree()
                with patch.object(planner, "_release_tags", return_value=tags):
                    self.assertEqual(self.select(merge), expected)

    def test_extra_edits_never_use_the_fast_path(self):
        for path in ("README.md", "strange\nfile", "rust-toolchain.toml", ".github/workflows/ci.yml", "crates/other/Cargo.toml"):
            with self.subTest(path=path):
                self.git("checkout", "-q", "--detach", self.base)
                self.bump()
                self.write(path, "additional change")
                self.assertEqual(self.select(self.merge_tree()), planner.Plan.FULL)

    def test_half_bumps_mismatches_and_mode_changes(self):
        for case in ("only lock", "only manifest", "mismatch", "chmod", "symlink", "delete", "rename", "resolution change"):
            with self.subTest(case=case):
                self.git("checkout", "-q", "--detach", self.base)
                if case != "only lock":
                    self.edit(MANIFEST, "rc.42", "rc.43")
                if case != "only manifest":
                    self.edit(LOCKFILE, "rc.42", "rc.44" if case == "mismatch" else "rc.43")
                if case == "symlink":
                    (self.repo / MANIFEST).unlink()
                    (self.repo / MANIFEST).symlink_to("../../Cargo.lock")
                if case == "chmod":
                    (self.repo / MANIFEST).chmod(0o755)
                if case == "delete":
                    (self.repo / MANIFEST).unlink()
                if case == "rename":
                    (self.repo / MANIFEST).rename(self.repo / "Server.toml")
                if case == "resolution change":
                    self.edit(LOCKFILE, "version = 4", "version = 3")
                self.assertEqual(self.select(self.merge_tree()), planner.Plan.FULL)

    def test_version_qualified_lock_references_must_not_be_left_stale(self):
        lock = (self.repo / LOCKFILE).read_text()
        self.write(LOCKFILE, lock + '\n[[package]]\nname = "consumer"\nversion = "1.0.0"\n'
                                   'dependencies = ["phoenix_ide 0.13.2-rc.42"]\n')
        self.set_base()
        self.edit(MANIFEST, "rc.42", "rc.43")
        self.edit(LOCKFILE, 'version = "0.13.2-rc.42"', 'version = "0.13.2-rc.43"')
        self.assertEqual(self.select(self.merge_tree()), planner.Plan.FULL)

    def test_stale_missing_and_incomplete_comparisons(self):
        self.bump()
        merge = self.merge_tree()
        self.git("update-ref", "refs/remotes/origin/main", merge)
        self.assertEqual(self.select(merge), planner.Plan.FULL)
        self.git("update-ref", "-d", "refs/remotes/origin/main")
        self.assertEqual(self.select(merge), planner.Plan.FULL)
        self.git("update-ref", "refs/remotes/origin/main", self.base)
        with patch.object(planner, "exact_changes", side_effect=ValueError("incomplete diff")):
            self.assertEqual(self.select(merge), planner.Plan.FULL)
        with self.assertRaisesRegex(ValueError, "not the tested PR merge"):
            self.select(self.base)

    def test_pr_head_is_not_the_tested_merge(self):
        self.bump()
        head = self.commit()
        self.assertEqual(self.select(head), planner.Plan.FULL)
        self.write("crates/unrelated.rs", "only on tested merge tree")
        self.commit()
        merge = self.merge_tree(head=head)
        self.assertEqual(self.select(merge), planner.Plan.FULL)

    def run_workflow_plan(self, merge, event="pull_request", *, branch="main", expect_failure=False):
        step = (ROOT / ".github/workflows/ci.yml").read_text().split("      - name: Compute check plan\n", 1)[1]
        shell = textwrap.dedent(step.split("        run: |\n", 1)[1].split("      - name:", 1)[0])
        out = self.root / "github-output"
        out.unlink(missing_ok=True)
        result = subprocess.run(
            ["bash", "-eo", "pipefail", "-c", shell], cwd=self.repo, capture_output=True, text=True,
            env={**os.environ, "CI": "true", "BASE_BRANCH": branch, "EVENT_BASE": self.base,
                 "GITHUB_EVENT_NAME": event, "GITHUB_SHA": merge, "GITHUB_OUTPUT": str(out),
                 "GITHUB_STEP_SUMMARY": str(self.root / "summary")},
        )
        if expect_failure:
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse(out.exists(), out)
            return result.stderr
        self.assertEqual(result.returncode, 0, result.stderr)
        return dict(line.split("=", 1) for line in out.read_text().splitlines())

    def test_workflow_uses_real_planner_for_fast_and_full_modes(self):
        self.bump()
        merge = self.merge_tree()
        fast = self.run_workflow_plan(merge)
        self.assertEqual({group for group in GROUPS if fast[group] == "true"}, {"fast"})
        self.assertEqual(fast["active_lanes"], "task")
        self.assertIn(merge, (self.root / "summary").read_text())
        for event in ("push", "workflow_dispatch"):
            full = self.run_workflow_plan(merge, event=event)
            self.assertEqual({group for group in GROUPS if full[group] == "true"}, GROUPS)
            self.assertEqual(full["check_all"], "1")
        self.assertEqual(self.run_workflow_plan(merge, branch=""), full)
        self.git("update-ref", "refs/remotes/origin/main", merge)
        self.assertEqual(self.run_workflow_plan(merge), full)

    def test_workflow_cannot_report_a_plan_for_the_wrong_checkout(self):
        self.bump()
        self.merge_tree()
        error = self.run_workflow_plan(self.base, expect_failure=True)
        self.assertIn("not the tested PR merge", error)

    def test_workflow_keeps_ordinary_path_selection(self):
        self.write("README.md", "documentation only")
        out = self.run_workflow_plan(self.merge_tree())
        self.assertEqual(out["check_base"], self.base)
        self.assertEqual(out["check_all"], "")
        self.assertEqual(out["active_lanes"], "task")

    def test_dependency_edits_without_server_version_change_use_normal_selection(self):
        self.write(LOCKFILE, (self.repo / LOCKFILE).read_text() + '\n[[package]]\nname = "added"\nversion = "5.0.0"\n')
        merge = self.merge_tree()
        self.assertEqual(self.select(merge), planner.Plan.PATHS)
        out = self.run_workflow_plan(merge)
        self.assertEqual(out["check_all"], "")
        self.assertEqual(out["check_base"], self.base)
        self.assertEqual(out["rust"], "true")
        self.assertNotIn("vitest", out["active_lanes"])

    def test_required_checks_and_job_side_gating(self):
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        for job, name, group in (
            ("plan_check", "plan check lanes", None),
            ("check-rust", "check (rust)", "rust"),
            ("check-clippy", "check (clippy)", "clippy"),
            ("check-e2e", "check (e2e)", "e2e"),
            ("check-ui", "check (ui/specs)", "ui"),
            ("check-fast", "check (task validation)", "fast"),
        ):
            with self.subTest(job=job):
                text = workflow.split(f"\n  {job}:\n", 1)[1].split("\n\n", 1)[0]
                self.assertIn(f"name: {name}\n", text)
                if group:
                    self.assertIn(f"needs.plan_check.outputs.{group} == 'true'", text)
                if job == "check-fast":
                    self.assertIn("needs.check-worker-budget.result", text)
                    self.assertIn('test "$EARLY_SOURCE" = success', text)
                    self.assertIn("./dev.py check --lanes task", text)
        for job in ("check-rust-build", "check-rust-split", "check-clippy", "check-e2e", "check-devpy", "check-ui", "check-fast"):
            body = workflow.split(f"\n  {job}:\n", 1)[1].split("\n\n", 1)[0]
            self.assertIn("PHOENIX_CHECK_ALL: ${{ needs.plan_check.outputs.check_all }}", body)
            self.assertIn("PHOENIX_CHECK_BASE: ${{ needs.plan_check.outputs.check_base }}", body)


if __name__ == "__main__":
    unittest.main()
