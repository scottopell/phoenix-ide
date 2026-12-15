import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import apple_ci_main as main


def workflow(name):
    return (ROOT / ".github/workflows" / f"{name}.yml").read_text()


class PrContract(unittest.TestCase):
    pr = workflow("apple-pr")

    def test_only_label_selected_pr_jobs_call_mac_workflows(self):
        self.assertIn("types: [opened, reopened, synchronize, labeled]", self.pr)
        self.assertNotIn("pull_request_target:", self.pr)
        self.assertNotIn("secrets:", self.pr)
        self.assertNotIn(": write", self.pr)
        for job, label, called in (
            ("macos", "macos", "macos-app"), ("bash-launch", "macos", "bash-launch"),
            ("helper", "macos", "release-helper"), ("ios", "ios", "ios"),
        ):
            body = self.pr.split(f"\n  {job}:\n")[1].split("\n\n")[0]
            self.assertIn(f"needs.select.outputs.{label} == 'true'", body)
            self.assertIn(f"uses: ./.github/workflows/{called}.yml", body)
            self.assertIn("source: ${{ github.event.pull_request.head.sha }}", body)
        for called in ("macos-app", "bash-launch", "release-helper", "ios"):
            reusable = workflow(called)
            self.assertNotIn("  pull_request:", reusable)
            self.assertNotIn("  push:", reusable)
            self.assertNotIn(": write", reusable)
            self.assertNotIn("${{ secrets.", reusable)
            self.assertIn("persist-credentials: false", reusable)
        self.assertNotIn("  pull_request_target:", workflow("ci"))
        self.assertNotIn("types: [opened, reopened, synchronize, labeled]", workflow("ci"))

    @unittest.skipUnless(shutil.which("jq"), "GitHub Ubuntu's jq is needed to exercise the actual selector")
    def test_live_pr_label_selector(self):
        # Execute the same shell and jq as the workflow; mock only GitHub's PR read.
        script = self.pr.split("        run: |\n", 1)[1].split("\n\n", 1)[0]
        script = "\n".join(line[10:] for line in script.splitlines())
        sha = "a" * 40
        for action, label, snapshot, live, live_sha, expected in (
            ("opened", "", [], [], sha, (False, False)),
            ("labeled", "ci:macos", ["ci:macos", "ci:ios"], ["ci:macos", "ci:ios"], sha, (True, False)),
            ("labeled", "ci:ios", ["ci:macos", "ci:ios"], ["ci:macos", "ci:ios"], sha, (False, True)),
            ("labeled", "documentation", ["ci:ios"], ["ci:ios"], sha, (False, False)),
            ("synchronize", "", ["ci:macos", "ci:ios"], ["ci:macos", "ci:ios"], sha, (True, True)),
            ("reopened", "", ["ci:macos"], ["ci:macos"], sha, (True, False)),
            ("synchronize", "", ["ci:macos", "ci:ios"], ["ci:ios"], sha, (False, True)),
            ("synchronize", "", ["ci:macos"], ["ci:ios"], sha, (False, False)),
            ("labeled", "ci:macos", ["ci:macos"], ["ci:macos"], "b" * 40, (False, False)),
        ):
            with self.subTest(action=action, label=label, snapshot=snapshot, live=live, live_sha=live_sha):
                response = {"state": "open", "base": {"ref": "main"},
                            "head": {"sha": live_sha, "repo": {"fork": True}},
                            "labels": [{"name": name} for name in live]}
                env = dict(os.environ, PR_DATA=json.dumps(response), REPO="owner/repo", PR="42",
                           HEAD=sha, ACTION=action, LABEL=label, GITHUB_OUTPUT="/dev/stdout",
                           WANT_MACOS=json.dumps("ci:macos" in snapshot), WANT_IOS=json.dumps("ci:ios" in snapshot))
                result = subprocess.run(
                    ["bash", "-c", "gh() { printf '%s' \"$PR_DATA\"; }\n" + script], env=env,
                    text=True, capture_output=True, check=True,
                )
                self.assertEqual(result.stdout.splitlines(), [
                    f"macos={json.dumps(expected[0])}", f"ios={json.dumps(expected[1])}",
                ])


class MainContract(unittest.TestCase):
    def test_suite_queue_is_after_immutable_selection_and_contains_source_and_reporting(self):
        controller = workflow("apple-main")
        plan, validate = controller.split("\n  validate:\n")
        self.assertIn('apple_ci_main.py select "$BEFORE" "$GITHUB_SHA"', plan)
        self.assertNotIn("    paths:", plan)
        self.assertIn("needs: plan", validate)
        self.assertIn("if: needs.plan.outputs.suites != '[]'", validate)
        self.assertIn("suite: ${{ fromJSON(needs.plan.outputs.suites) }}", validate)
        self.assertIn("group: apple-main-${{ matrix.suite }}\n      cancel-in-progress: false", validate)
        wrapper = workflow("apple-main-suite")
        self.assertIn("git/ref/heads/main", wrapper)
        self.assertEqual(wrapper.count("source: ${{ needs.source.outputs.sha }}"), 4)
        self.assertIn("needs: [source, macos, bash-launch, helper, ios]", wrapper)
        self.assertIn("if: always()", wrapper)
        self.assertNotIn("apple-main-", workflow("ci"))

    def test_report_does_not_confuse_launch_failure_with_capacity(self):
        prefix = f"ios / Validate ios at {'a' * 40} / "
        jobs = [
            {"name": prefix + "fixture tests", "conclusion": "cancelled", "steps": [], "html_url": "fixture-url"},
            {"name": prefix + "unit tests", "conclusion": "failure", "html_url": "unit-url",
             "steps": [{"name": "Build and test unit scheme", "conclusion": "failure"}]},
            {"name": "other suite / ...", "conclusion": "failure", "html_url": "wrong-url"},
        ]
        message = main.describe("ios", "a" * 40, jobs)
        self.assertIn("no completed validation (cancelled)", message)
        self.assertIn("failed in Build and test unit scheme", message)
        self.assertNotIn("wrong-url", message)
        self.assertIn("Linux job could not resolve main", main.describe("ios", "", []))

    def test_success_does_not_close_stale_failure(self):
        for still_current in (False, True):
            with self.subTest(still_current=still_current), patch.dict(os.environ, {
                "GITHUB_REPOSITORY": "owner/repo", "GITHUB_RUN_ID": "52", "GITHUB_RUN_ATTEMPT": "1",
                "GITHUB_SHA": "a" * 40, "GITHUB_SERVER_URL": "https://github.com",
            }), patch.object(main, "api_rows", return_value=[{"number": 8, "title": main.TITLES["ios"]}]), \
                    patch.object(main, "still_current", return_value=still_current), patch.object(main, "gh") as gh:
                main.report("ios", "b" * 40, "success")
                if still_current:
                    self.assertEqual(gh.call_args.args[:3], ("issue", "close", "8"))
                else:
                    gh.assert_not_called()


if __name__ == "__main__":
    unittest.main()
