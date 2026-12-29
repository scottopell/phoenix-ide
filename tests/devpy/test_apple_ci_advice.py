import importlib.util
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace
from unittest import mock


ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("apple_ci_advice", ROOT / "scripts/apple_ci_advice.py")
advice = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = advice
SPEC.loader.exec_module(advice)
REPO = "example/phoenix-ide"
NUMBER = 18
BASE, HEAD, MERGE_BASE = [c * 40 for c in "abc"]
OPEN = advice.Snapshot(BASE, HEAD, True, frozenset())
MAC, IOS = "ci:macos", "ci:ios"
APP, LAUNCHD, BASH, HELPER = "ci:app", "ci:launchd", "ci:bash", "ci:helper"


def impact(*suites, complete=True, premerge=None):
    return SimpleNamespace(suites=suites, complete=complete,
                           premerge_suites=frozenset(suites if premerge is None else premerge))


def pr(*labels, base_ref="main", head=HEAD):
    return {
        "number": NUMBER, "state": "open", "draft": True,
        "base": {"ref": base_ref, "sha": BASE, "repo": {"full_name": REPO}},
        "head": {"sha": head, "ref": "attacker-branch", "repo": {"full_name": "evil/fork"}},
        "labels": [{"name": label} for label in labels],
    }


class AdviceWorkflowTests(unittest.TestCase):
    def test_workflow_uses_trusted_base_and_only_comment_write_authority(self):
        workflow = (ROOT / ".github/workflows/apple-advice.yml").read_text()
        self.assertIn("  pull_request_target:\n    branches: [main]\n", workflow)
        self.assertIn("types: [opened, reopened, synchronize, labeled, unlabeled, edited, closed]", workflow)
        self.assertIn("base.repo.full_name == github.repository", workflow)
        self.assertIn("base.ref == 'main'", workflow)
        self.assertIn("\npermissions: {}\n", workflow)
        self.assertEqual(re.findall(r"^\s*(\S+): write$", workflow, re.M), ["pull-requests"])
        self.assertIn("contents: read", workflow)
        self.assertIn("continue-on-error: true", workflow)
        self.assertIn("group: apple-ci-advice-pr-${{ github.event.number }}", workflow)
        self.assertIn("cancel-in-progress: false", workflow)
        self.assertEqual(re.findall(r"uses: (\S+)", workflow), [
            "actions/checkout@de0fac2e4500dabe0009e67214ff5f5447ce83dd",
        ])
        self.assertIn("repository: ${{ github.repository }}", workflow)
        self.assertIn("ref: ${{ github.sha }}", workflow)
        self.assertIn("persist-credentials: false", workflow)
        self.assertEqual(re.findall(r"run: (.*)", workflow), ["python3 -E -s scripts/apple_ci_advice.py"])


class AdviceEntryPointTests(unittest.TestCase):
    def test_uses_the_event_only_to_scope_live_reads_and_writes(self):
        with tempfile.TemporaryDirectory() as tmp:
            event_path = Path(tmp, "event.json")
            event = {"number": NUMBER, "action": "unlabeled", "pull_request": pr(head="stale-fork-data")}
            env = {
                "GITHUB_EVENT_NAME": "pull_request_target", "GITHUB_EVENT_PATH": str(event_path),
                "GITHUB_REPOSITORY": REPO, "GH_TOKEN": "fake-token",
            }
            fake_module = SimpleNamespace(compare=mock.Mock())
            with (
                mock.patch.dict(os.environ, env),
                mock.patch.dict(sys.modules, {"apple_ci_impact": fake_module}),
                mock.patch.object(advice, "GitHub") as github,
                mock.patch.object(advice, "git") as git,
                mock.patch.object(advice, "reconcile") as reconcile,
            ):
                event_path.write_text(json.dumps(event))
                advice.main()
                github.assert_called_once_with(REPO, NUMBER, "fake-token")
                self.assertNotIn("GH_TOKEN", os.environ)
                self.assertEqual(git.call_args.args[1:], ("init", "--bare", "--template="))
                reconcile.assert_called_once_with(
                    github.return_value, classify=fake_module.compare,
                    cwd=git.call_args.args[0], remote=f"https://github.com/{REPO}.git",
                )

                github.reset_mock()
                event["pull_request"] = pr(base_ref="another-base")
                event_path.write_text(json.dumps(event))
                advice.main()
                github.assert_not_called()


class AdviceApiTests(unittest.TestCase):
    def test_draft_fork_uses_live_pr_sha_and_only_managed_labels(self):
        github = advice.GitHub(REPO, NUMBER, "fake-token")
        with mock.patch.object(github, "_api", return_value=pr("bug", IOS)) as call:
            self.assertEqual(github.snapshot(), replace(OPEN, labels=frozenset({IOS})))
            call.assert_called_once_with("GET", f"repos/{REPO}/pulls/{NUMBER}")
        with mock.patch.object(github, "_api", return_value=pr(base_ref="release")):
            self.assertIsNone(github.snapshot())
        with mock.patch.object(github, "_api", return_value=pr(head="--option")):
            with self.assertRaisesRegex(advice.AdviceError, "Invalid current pull request"):
                github.snapshot()

    def test_paginated_scan_repairs_duplicates_without_touching_lookalikes(self):
        bot = {"id": advice.BOT_ID, "login": "github-actions[bot]", "type": "Bot"}
        owned = {"user": bot, "body": advice.MARKER + "\nOld advice"}
        pages = [
            [dict(owned, id=2, user=dict(bot, id=99)), dict(owned, id=900)],
            [dict(owned, id=500), dict(owned, id=900), dict(owned, id=3, body="Not headed by " + advice.MARKER)],
        ]
        github = advice.GitHub(REPO, NUMBER, "fake-token")
        new_body = advice.MARKER + "\nNew advice"
        with mock.patch.object(advice.subprocess, "run", return_value=SimpleNamespace(stdout=json.dumps(pages))) as run:
            self.assertTrue(advice.apply_comment(github, github.owned_comments(), new_body))

        listing, edit, delete = run.call_args_list
        self.assertEqual(listing.args[0], [
            "gh", "api", "--hostname", "github.com", "--method", "GET",
            f"repos/{REPO}/issues/{NUMBER}/comments?per_page=100", "--paginate", "--slurp",
        ])
        self.assertEqual(edit.args[0][-5:], ["--method", "PATCH", f"repos/{REPO}/issues/comments/500", "--input", "-"])
        self.assertEqual(json.loads(edit.kwargs["input"]), {"body": new_body})
        self.assertEqual(delete.args[0][-3:], ["--method", "DELETE", f"repos/{REPO}/issues/comments/900"])

    def test_failed_comment_listing_is_not_empty(self):
        github = advice.GitHub(REPO, NUMBER, "fake-token")
        for invalid in ([], [[None]], [[], {}]):
            with mock.patch.object(github, "_api", return_value=invalid):
                with self.assertRaises(advice.AdviceError):
                    github.owned_comments()


class AdviceReconcileTests(unittest.TestCase):
    def setUp(self):
        self.github = mock.Mock(number=NUMBER)
        self.github.snapshot.return_value = OPEN
        self.github.owned_comments.return_value = []
        merge_base = mock.patch.object(advice, "git_merge_base", return_value=MERGE_BASE)
        self.merge_base = merge_base.start()
        self.addCleanup(merge_base.stop)
        self.compare = mock.Mock(return_value=impact(*advice.SUITES))
        self.cwd = Path("bare-data")

    def reconcile(self):
        advice.reconcile(self.github, classify=self.compare, cwd=self.cwd, remote="trusted-remote")

    def test_uses_immutable_merge_base_and_names_only_affected_suites(self):
        self.compare.return_value = impact("native-launchd", "helper")
        self.reconcile()
        self.compare.assert_called_once_with(MERGE_BASE, HEAD, cwd=self.cwd)
        body = self.github.create.call_args.args[0]
        self.assertIn("Routine Apple coverage on main:** native launchd, Mac helper qualification.", body)
        self.assertIn(f"`{LAUNCHD}` runs the full suite: native launchd.", body)
        self.assertIn(f"`{HELPER}` runs the full suite: Mac helper qualification.", body)
        self.assertNotIn(MAC, body)
        self.assertIn("No label is required", body)
        self.assertIn(f"head `{HEAD}` against `main` at `{BASE}`", body)
        self.assertNotIn(IOS, body)

    def test_shared_rust_reports_routine_main_coverage_without_suggesting_full_mac(self):
        self.compare.return_value = impact("native-launchd", "bash-launch", premerge=())
        self.reconcile()
        (body,) = self.github.create.call_args.args
        self.assertIn("Routine Apple coverage on main:** native launchd, Bash launch.", body)
        self.assertIn("not a reason to request the full pre-merge suite", body)
        self.assertNotIn(MAC, body)
        self.assertNotIn(IOS, body)

    def test_adding_label_updates_then_removes_and_unlabeling_advises_again(self):
        self.github.snapshot.return_value = replace(OPEN, labels=frozenset({MAC}))
        self.github.owned_comments.return_value = [(9, "Old")]
        self.reconcile()
        comment_id, body = self.github.update.call_args.args
        self.assertEqual(comment_id, 9)
        self.assertIn(IOS, body)
        self.assertNotIn(MAC, body)

        self.github.snapshot.return_value = replace(OPEN, labels=frozenset({MAC, IOS}))
        self.compare.reset_mock()
        self.reconcile()
        self.github.delete.assert_called_once_with(9)
        self.compare.assert_not_called()

        self.github.snapshot.return_value = OPEN
        self.github.owned_comments.return_value = []
        self.reconcile()
        (body,) = self.github.create.call_args.args
        self.assertNotIn(MAC, body)
        for label in (APP, LAUNCHD, BASH, HELPER, IOS):
            self.assertIn(label, body)

    def test_no_impact_or_closed_clears_advice_and_out_of_scope_does_not_write(self):
        for state in (OPEN, replace(OPEN, open=False), None):
            with self.subTest(state=state):
                self.github.reset_mock()
                self.github.snapshot.return_value = state
                self.github.owned_comments.return_value = [(4, "Old")]
                self.compare.return_value = impact()
                self.reconcile()
                self.github.create.assert_not_called()
                self.github.update.assert_not_called()
                if state is None:
                    self.github.delete.assert_not_called()
                    self.github.owned_comments.assert_not_called()
                else:
                    self.github.delete.assert_called_once_with(4)

    def test_unknown_comparison_recommends_only_missing_labels(self):
        self.github.snapshot.return_value = replace(OPEN, labels=frozenset({IOS}))
        self.compare.return_value = impact("ios", complete=False)
        self.reconcile()
        body = self.github.create.call_args.args[0]
        self.assertIn("could not be determined completely", body)
        self.assertIn(APP, body)
        self.assertIn(LAUNCHD, body)
        self.assertIn(BASH, body)
        self.assertIn(HELPER, body)
        self.assertNotIn(MAC, body)
        self.assertNotIn(IOS, body)

    def test_clear_advice_when_all_affected_suites_are_requested(self):
        self.github.snapshot.return_value = replace(OPEN, labels=frozenset({BASH}))
        self.github.owned_comments.return_value = [(9, "Old")]
        self.compare.return_value = impact("bash-launch")
        self.reconcile()
        self.github.delete.assert_called_once_with(9)

    def test_advice_deduplicates_and_respects_covered_narrow_and_broad_suites(self):
        self.github.snapshot.return_value = replace(OPEN, labels=frozenset({BASH}))
        self.compare.return_value = impact("bash-launch", "native-launchd")
        self.reconcile()
        body = self.github.create.call_args.args[0]
        self.assertEqual(body.count("Bash launch"), 1)
        self.assertNotIn(BASH, body)
        self.assertIn(LAUNCHD, body)
        self.assertNotIn(MAC, body)

        self.github.reset_mock()
        self.github.snapshot.return_value = replace(OPEN, labels=frozenset({MAC}))
        self.compare.return_value = impact(*advice.SUITES, complete=False)
        self.reconcile()
        body = self.github.create.call_args.args[0]
        for label in (APP, LAUNCHD, BASH, HELPER):
            self.assertNotIn(label, body)
        self.assertIn(IOS, body)
        self.assertNotIn(MAC, body)
        self.assertIn("could not be determined completely", body)

    def test_failed_git_comparison_is_unknown_not_no_impact(self):
        self.merge_base.side_effect = subprocess.CalledProcessError(1, "git")
        self.reconcile()
        self.compare.assert_not_called()
        (body,) = self.github.create.call_args.args
        for label in (APP, LAUNCHD, BASH, HELPER, IOS):
            self.assertIn(label, body)
        self.assertNotIn(MAC, body)

    def test_revalidates_head_base_and_labels_before_any_write(self):
        for change in ({"head": "d" * 40}, {"base": "e" * 40}, {"labels": frozenset({MAC})}):
            with self.subTest(change=change):
                current = replace(OPEN, **change)
                self.github.reset_mock()
                self.github.snapshot.side_effect = [OPEN, current, current, current, current]
                self.reconcile()
                (body,) = self.github.create.call_args.args
                self.github.create.assert_called_once()
                self.assertIn(current.head, body)
                self.assertIn(current.base, body)
                broad_covered = MAC in current.labels
                for label in (APP, LAUNCHD, BASH, HELPER):
                    self.assertEqual(label in body, not broad_covered)
                self.assertEqual(IOS in body, IOS not in current.labels)

    def test_repairs_write_racing_with_label_and_does_not_post_a_second_comment(self):
        labeled = replace(OPEN, labels=frozenset({MAC, IOS}))
        self.github.snapshot.side_effect = [OPEN, OPEN, labeled, labeled, labeled, labeled]
        self.github.owned_comments.side_effect = [[], [(11, "Just posted")]]
        self.reconcile()
        self.github.create.assert_called_once()
        self.github.delete.assert_called_once_with(11)

    def test_continuous_pr_changes_never_write_a_known_stale_comparison(self):
        newer = replace(OPEN, head="d" * 40)
        self.github.snapshot.side_effect = [OPEN, newer] * advice.RETRIES
        with self.assertRaisesRegex(advice.AdviceError, "Pull request changed"):
            self.reconcile()
        self.github.create.assert_not_called()
        self.github.update.assert_not_called()
        self.github.delete.assert_not_called()

    def test_noop_does_not_rewrite_the_same_body(self):
        self.reconcile()
        self.github.owned_comments.return_value = [(5, self.github.create.call_args.args[0])]
        self.github.reset_mock()
        self.reconcile()
        self.github.create.assert_not_called()
        self.github.update.assert_not_called()
        self.github.delete.assert_not_called()


class AdviceGitTests(unittest.TestCase):
    def test_bare_fetch_compares_fork_from_actual_merge_base(self):
        with mock.patch.object(sys, "path", [str(ROOT / "scripts"), *sys.path]):
            from apple_ci_impact import compare

        with tempfile.TemporaryDirectory() as tmp:
            remote = Path(tmp, "remote")
            remote.mkdir()
            advice.git(remote, "init", "-b", "main", "--template=")
            advice.git(remote, "config", "user.name", "Fixture")
            advice.git(remote, "config", "user.email", "fixture@example.invalid")

            def commit(filename):
                path = remote / filename
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text("exit 99\n")
                advice.git(remote, "add", filename)
                advice.git(remote, "commit", "-m", filename)
                return advice.git(remote, "rev-parse", "HEAD")

            shared = commit("common")
            advice.git(remote, "switch", "-c", "fork")
            head = commit("ios/untrusted-script.py")
            advice.git(remote, "update-ref", f"refs/pull/{NUMBER}/head", head)
            advice.git(remote, "switch", "main")
            advice.git(remote, "branch", "-D", "fork")
            base_tip = commit("macos/Phoenix/MainOnly.swift")
            snapshot = replace(OPEN, base=base_tip, head=head)
            for exact_fetch in (True, False):
                with self.subTest(exact_fetch=exact_fetch):
                    bare = Path(tmp, str(exact_fetch))
                    bare.mkdir()
                    advice.git(bare, "init", "--bare", "--template=")
                    git = advice.git

                    def fetch(cwd, *args):
                        if not exact_fetch and args[0] == "fetch" and args[-2:] == (base_tip, head):
                            raise subprocess.CalledProcessError(1, "git fetch")
                        return git(cwd, *args)

                    with mock.patch.object(advice, "git", side_effect=fetch):
                        actual = advice.git_merge_base(bare, str(remote), NUMBER, snapshot)
                    self.assertEqual(actual, shared)
                    result = compare(actual, head, cwd=bare)
                    self.assertTrue(result.complete)
                    self.assertEqual(result.suites, {"ios"})
                    self.assertFalse((bare / "ios").exists())
                    self.assertFalse((bare / "index").exists())
                    self.assertEqual(advice.git(bare, "for-each-ref"), "")


if __name__ == "__main__":
    unittest.main()
