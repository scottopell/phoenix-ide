from contextlib import redirect_stdout
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import apple_ci_main as main


def workflow(name):
    return (ROOT / ".github/workflows" / f"{name}.yml").read_text()


class PrContract(unittest.TestCase):
    pr = workflow("apple-pr")

    def test_only_capability_selected_pr_jobs_call_mac_workflows(self):
        self.assertIn("types: [opened, reopened, synchronize, labeled]", self.pr)
        self.assertNotIn("pull_request_target:", self.pr)
        self.assertNotIn("secrets:", self.pr)
        self.assertNotIn(": write", self.pr)
        for job, output, called in (
            ("macos-app", "macos_app", "macos-app"), ("native-launchd", "native_launchd", "macos-app"),
            ("bash-launch", "bash_launch", "bash-launch"), ("helper", "helper", "release-helper"),
            ("ios", "ios", "ios"),
        ):
            body = self.pr.split(f"\n  {job}:\n")[1].split("\n\n")[0]
            self.assertIn(f"needs.select.outputs.{output} == 'true'", body)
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
    def test_live_pr_selector_intersects_event_snapshot_and_current_state(self):
        script = self.pr.split("        run: |\n", 1)[1].split("\n\n", 1)[0]
        script = "\n".join(line[10:] for line in script.splitlines())
        sha = "a" * 40
        cases = (
            # action, label, event snapshot, current labels, current sha, state, base, expected jobs
            ("opened", "", [], [], sha, "open", "main", (False, False, False, False, False)),
            ("labeled", "ci:macos", ["ci:macos", "ci:ios"], ["ci:macos", "ci:ios"], sha, "open", "main", (True, True, True, True, False)),
            ("labeled", "ci:ios", ["ci:macos", "ci:ios"], ["ci:macos", "ci:ios"], sha, "open", "main", (False, False, False, False, True)),
            ("labeled", "ci:app", ["ci:macos", "ci:app"], ["ci:macos", "ci:app"], sha, "open", "main", (True, False, False, False, False)),
            ("labeled", "ci:bash", ["ci:macos", "ci:bash"], ["ci:macos", "ci:bash"], sha, "open", "main", (False, False, True, False, False)),
            ("labeled", "documentation", ["ci:ios"], ["ci:ios"], sha, "open", "main", (False, False, False, False, False)),
            ("synchronize", "", ["ci:macos", "ci:ios", "ci:app"], ["ci:macos", "ci:ios", "ci:app"], sha, "open", "main", (True, True, True, True, True)),
            ("reopened", "", ["ci:macos"], ["ci:macos"], sha, "open", "main", (True, True, True, True, False)),
            ("labeled", "ci:helper", ["ci:helper"], ["ci:helper"], sha, "open", "main", (False, False, False, True, False)),
            ("synchronize", "", ["ci:launchd", "ci:bash"], ["ci:launchd", "ci:bash"], sha, "open", "main", (False, True, True, False, False)),
            ("reopened", "", ["ci:launchd"], ["ci:launchd"], sha, "open", "main", (False, True, False, False, False)),
            ("synchronize", "", ["ci:macos", "ci:ios"], ["ci:ios"], sha, "open", "main", (False, False, False, False, True)),
            ("synchronize", "", ["ci:macos"], ["ci:ios"], sha, "open", "main", (False, False, False, False, False)),
            ("labeled", "ci:app", ["ci:macos", "ci:app"], ["ci:macos"], sha, "open", "main", (False, False, False, False, False)),
            ("labeled", "ci:macos", ["ci:macos"], ["ci:macos"], "b" * 40, "open", "main", (False, False, False, False, False)),
            ("labeled", "ci:macos", ["ci:macos"], ["ci:macos"], sha, "closed", "main", (False, False, False, False, False)),
            ("labeled", "ci:macos", ["ci:macos"], ["ci:macos"], sha, "open", "release", (False, False, False, False, False)),
        )
        for action, label, snapshot, live, live_sha, state, base, expected in cases:
            with self.subTest(action=action, label=label, snapshot=snapshot, live=live, live_sha=live_sha):
                response = {"state": state, "base": {"ref": base}, "head": {"sha": live_sha, "repo": {"fork": True}},
                            "labels": [{"name": name} for name in live]}
                env = dict(os.environ, PR_DATA=json.dumps(response), REPO="owner/repo", PR="42",
                           HEAD=sha, ACTION=action, LABEL=label, GITHUB_OUTPUT="/dev/stdout",
                           WANT_MACOS=json.dumps("ci:macos" in snapshot), WANT_IOS=json.dumps("ci:ios" in snapshot),
                           WANT_APP=json.dumps("ci:app" in snapshot), WANT_LAUNCHD=json.dumps("ci:launchd" in snapshot),
                           WANT_BASH=json.dumps("ci:bash" in snapshot), WANT_HELPER=json.dumps("ci:helper" in snapshot))
                result = subprocess.run(
                    ["bash", "-c", "gh() { printf '%s' \"$PR_DATA\"; }\n" + script], env=env,
                    text=True, capture_output=True, check=True,
                )
                self.assertEqual(result.stdout.splitlines(), [
                    f"macos_app={json.dumps(expected[0])}", f"native_launchd={json.dumps(expected[1])}",
                    f"bash_launch={json.dumps(expected[2])}", f"helper={json.dumps(expected[3])}",
                    f"ios={json.dumps(expected[4])}",
                ])


class MainContract(unittest.TestCase):
    def test_suite_queue_is_after_immutable_selection_and_contains_source_and_reporting(self):
        controller = workflow("apple-main")
        plan, validate = controller.split("\n  validate:\n")
        self.assertIn('apple_ci_main.py select "$BEFORE" "$GITHUB_SHA"', plan)
        self.assertIn('apple_ci_main.py select-suite "$SUITE"', plan)
        self.assertIn("if: github.ref == 'refs/heads/main'", plan)
        self.assertIn("  workflow_dispatch:", plan)
        self.assertIn(f"options: [{', '.join(main.SUITES)}]", plan)
        self.assertNotIn("    paths:", plan)
        self.assertIn("needs: plan", validate)
        self.assertIn("if: needs.plan.outputs.suites != '[]'", validate)
        self.assertIn("suite: ${{ fromJSON(needs.plan.outputs.suites) }}", validate)
        self.assertIn("group: apple-main-${{ matrix.suite }}\n      cancel-in-progress: false", validate)
        wrapper = workflow("apple-main-suite")
        self.assertEqual(wrapper.count("source: ${{ needs.source.outputs.sha }}"), 4)
        self.assertEqual(wrapper.count("if: needs.source.outputs.sha != '' &&"), 3)
        self.assertIn("needs: [source, private-route, macos, bash-launch, helper, ios]", wrapper)
        self.assertIn("if: always() && needs.source.outputs.handed_off != 'true'", wrapper)
        self.assertIn('run: echo "number=$GITHUB_RUN_ATTEMPT" >> "$GITHUB_OUTPUT"', wrapper)
        self.assertIn("SOURCE_ATTEMPT: ${{ needs.source.outputs.attempt }}", wrapper)
        self.assertNotIn("apple-main-", workflow("ci"))

    def test_only_linux_source_has_dispatch_permissions(self):
        controller_plan, validate = workflow("apple-main").split("\n  validate:\n")
        self.assertNotIn(": write", controller_plan)
        self.assertNotIn("statuses:", controller_plan)
        self.assertEqual(validate.count("statuses: read"), 1)
        self.assertIn("uses: ./.github/workflows/apple-main-suite.yml", validate)
        self.assertIn("actions: write", validate)  # Reusable workflow permission ceiling; no runner.
        header, wrapper = workflow("apple-main-suite").split("\n  source:\n")
        source, other_jobs = wrapper.split("\n  macos:\n")
        self.assertNotIn(": write", header)
        self.assertIn("runs-on: ubuntu-latest", source)
        self.assertIn("actions: write", source)
        self.assertNotIn("issues: write", source)
        self.assertIn("ref: ${{ github.sha }}", source)
        self.assertIn("persist-credentials: false", source)
        self.assertIn("GH_TOKEN: ${{ github.token }}", source)
        self.assertIn('apple_ci_main.py resolve-source "$SUITE"', source)
        mac_jobs, report = other_jobs.split("\n  report:\n")
        self.assertEqual(mac_jobs.count("permissions:\n      contents: read\n    uses:"), 4)
        self.assertEqual(workflow("apple-main-suite").count("statuses:"), 1)
        route = mac_jobs.split("\n  private-route:\n")[1].split("\n  bash-launch:\n")[0]
        self.assertIn("permissions:\n      contents: read\n      statuses: read\n    outputs:", route)
        self.assertIn("runs-on: ubuntu-latest", route)
        self.assertIn("timeout-minutes: 30", route)
        self.assertIn("ref: ${{ github.sha }}", route)
        self.assertIn("persist-credentials: false", route)
        self.assertNotIn("secrets.", route)
        self.assertNotIn(": write", mac_jobs)
        self.assertIn("actions: read", report)
        self.assertIn("issues: write", report)
        self.assertNotIn("actions: write", report)

    def test_private_bash_is_push_only_and_requires_success_for_skip_and_credit(self):
        wrapper = workflow("apple-main-suite")
        route, rest = wrapper.split("\n  private-route:\n")[1].split("\n  bash-launch:\n")
        hosted, rest = rest.split("\n  helper:\n")
        report = rest.split("\n  report:\n")[1]
        self.assertIn("needs: source", route)
        self.assertIn("github.event_name == 'push' && github.run_attempt == 1", route)
        self.assertIn("github.repository_id == '1152151096'", route)
        self.assertIn("inputs.suite == 'bash-launch'", route)
        self.assertIn("needs.source.result == 'success' && needs.source.outputs.sha != ''", route)
        self.assertIn("SOURCE: ${{ needs.source.outputs.sha }}", route)
        self.assertIn('apple_ci_main.py route-private "$SUITE" "$SOURCE" "$BEFORE" >> "$GITHUB_OUTPUT"', route)
        self.assertIn("needs.source.outputs.sha == github.sha", route)
        self.assertIn("route: ${{ steps.route.outputs.route }}", route)
        self.assertIn("needs: [source, private-route]", hosted)
        verified = "needs.private-route.result == 'success' && needs.private-route.outputs.route == 'private'"
        # Match the entire condition: a rerun cannot reuse a prior private result,
        # and a failed/skipped/cancelled router cannot suppress otherwise eligible hosted Bash.
        hosted_if = hosted.split("    if: >-\n", 1)[1].split("    permissions:", 1)[0]
        self.assertEqual(
            " ".join(hosted_if.split()),
            "!cancelled() && needs.source.result == 'success' && needs.source.outputs.sha != '' && "
            "inputs.suite == 'bash-launch' && !(github.event_name == 'push' && github.run_attempt == 1 && " + verified + ")",
        )
        self.assertIn("uses: ./.github/workflows/bash-launch.yml", hosted)
        self.assertIn(
            "github.event_name == 'push' && github.run_attempt == 1 && inputs.suite == 'bash-launch' && "
            "needs.source.result == 'success' && needs.source.outputs.sha != '' && " + verified +
            " && needs.bash-launch.result == 'skipped' && 'private' ||", " ".join(report.split()),
        )
        for job in ("macos", "bash-launch", "helper", "ios"):
            self.assertIn(f"needs.{job}.result == 'success' && 'success' ||", report)
        self.assertEqual(wrapper.count("needs.private-route.outputs.route"), 2)

    def test_dispatch_selects_only_one_known_suite(self):
        for suite in main.SUITES:
            with self.subTest(suite=suite), redirect_stdout(io.StringIO()) as output:
                main.cli(["select-suite", suite])
                self.assertEqual(json.loads(output.getvalue().removeprefix("suites=")), [suite])
        with self.assertRaises(SystemExit):
            main.cli(["select-suite", "all"])

    def test_older_event_hands_off_when_its_suite_recipe_changed_on_main(self):
        with tempfile.TemporaryDirectory() as directory:
            origin = Path(directory) / "origin"
            runner = Path(directory) / "runner"
            origin.mkdir()

            def git(cwd, *args):
                return subprocess.run(
                    ["git", *args], cwd=cwd, text=True, capture_output=True, check=True,
                ).stdout.strip()

            def commit(path, text):
                file = origin / path
                file.parent.mkdir(parents=True, exist_ok=True)
                file.write_text(text)
                git(origin, "add", path)
                git(origin, "-c", "user.name=Workflow fixture", "-c", "user.email=fixture@example.invalid",
                    "-c", "commit.gpgSign=false", "-c", "core.hooksPath=/dev/null", "commit", "-qm", path)
                return git(origin, "rev-parse", "HEAD")

            git(origin, "init", "-q", "--initial-branch=main", "--object-format=sha1")
            trigger = commit(".github/workflows/ios.yml", "older iOS recipe\n")
            git(Path(directory), "clone", "-q", str(origin), str(runner))
            git(runner, "checkout", "--detach", trigger)
            compare = main.compare
            with patch.object(main, "ROOT", runner), patch.object(main, "gh") as gh, \
                    patch.object(main, "compare", side_effect=lambda base, head: compare(base, head, cwd=runner)), \
                    patch.object(main, "summary"), patch.dict(os.environ, {
                        "GITHUB_SHA": trigger, "GITHUB_REPOSITORY": "owner/repo",
                    }):
                new_sources = commit("ios/example.swift", "new app inputs\n")
                with redirect_stdout(io.StringIO()) as output:
                    main.cli(["resolve-source", "ios"])
                self.assertEqual(output.getvalue(), f"sha={new_sources}\n")
                gh.assert_not_called()

                # The newer pending run could have been replaced; only its recipe is now valid.
                new_recipe = commit(".github/workflows/ios.yml", "newer iOS recipe\n")
                with redirect_stdout(io.StringIO()) as output:
                    main.cli(["resolve-source", "ios"])
                self.assertEqual(output.getvalue(), "handed_off=true\n")
                gh.assert_called_once_with(
                    "workflow", "run", "apple-main.yml", "--repo", "owner/repo", "--ref", "main", "-f", "suite=ios",
                )
                self.assertEqual(git(runner, "rev-parse", "HEAD"), trigger)

                gh.reset_mock()
                self.assertEqual(main.resolve_source("helper", trigger, "owner/repo"), new_recipe)
                self.assertEqual(main.resolve_source("ios", new_recipe, "owner/repo"), new_recipe)
                gh.assert_not_called()

                for path, affected in (
                    ("macos-app.yml", {"macos-app", "native-launchd"}),
                    ("bash-launch.yml", {"bash-launch"}),
                    ("release-helper.yml", {"helper"}),
                    ("apple-main.yml", set(main.SUITES)),
                    ("apple-main-suite.yml", set(main.SUITES)),
                ):
                    new = commit(f".github/workflows/{path}", "recipe change\n")
                    main.fetch_main()
                    self.assertEqual({s for s in main.SUITES if main.recipe_changed(s, new_recipe, new)}, affected)
                    new_recipe = new

                # The script changes during the migration; a later rotation changes only the data.
                old_trigger = new_recipe
                commit("scripts/apple_ci_main.py", "external pin loader\n")
                migrated = commit(main.BASH_CONTROL_PIN_PATH, "a" * 40 + "\n")
                self.assertIsNone(main.resolve_source("bash-launch", old_trigger, "owner/repo"))
                gh.assert_called_once_with(
                    "workflow", "run", "apple-main.yml", "--repo", "owner/repo", "--ref", "main", "-f", "suite=bash-launch",
                )
                gh.reset_mock()
                rotated = commit(main.BASH_CONTROL_PIN_PATH, "b" * 40 + "\n")
                self.assertIsNone(main.resolve_source("bash-launch", migrated, "owner/repo"))
                gh.assert_called_once_with(
                    "workflow", "run", "apple-main.yml", "--repo", "owner/repo", "--ref", "main", "-f", "suite=bash-launch",
                )
                gh.reset_mock()
                self.assertFalse(main.still_current("bash-launch", migrated, migrated))
                self.assertFalse(main.still_current("bash-launch", rotated, migrated))
                for suite in set(main.SUITES) - {"bash-launch"}:
                    with self.subTest(suite=suite):
                        self.assertEqual(main.resolve_source(suite, migrated, "owner/repo"), rotated)
                        self.assertTrue(main.still_current(suite, migrated, migrated))
                self.assertTrue(main.still_current("bash-launch", rotated, rotated))
                gh.assert_not_called()
                ios = commit("ios/PhoenixMobile/example.swift", "// newer iOS change\n")
                self.assertEqual(main.resolve_source("ios", migrated, "owner/repo"), ios)
                self.assertFalse(main.still_current("ios", migrated, migrated))
                self.assertTrue(main.still_current("bash-launch", rotated, rotated))
                gh.assert_not_called()

                gh.side_effect = subprocess.CalledProcessError(1, "gh")
                with redirect_stdout(io.StringIO()) as output, self.assertRaises(subprocess.CalledProcessError):
                    main.cli(["resolve-source", "ios"])
                self.assertEqual(output.getvalue(), "")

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
        self.assertIn("Linux job did not select a main commit", main.describe("ios", "", []))

    def test_success_does_not_close_stale_failure(self):
        for still_current in (False, True):
            with self.subTest(still_current=still_current), patch.dict(os.environ, {
                "GITHUB_REPOSITORY": "owner/repo", "GITHUB_RUN_ID": "52", "GITHUB_RUN_ATTEMPT": "1",
                "GITHUB_SHA": "a" * 40, "GITHUB_SERVER_URL": "https://github.com",
            }), patch.object(main, "api_rows", return_value=[{"number": 8, "title": main.TITLES["ios"]}]), \
                    patch.object(main, "still_current", return_value=still_current), patch.object(main, "gh") as gh:
                main.report("ios", "b" * 40, 1, "success")
                if still_current:
                    self.assertEqual(gh.call_args.args[:3], ("issue", "close", "8"))
                else:
                    gh.assert_not_called()

    def test_partial_bash_rerun_needs_hosted_evidence(self):
        source = "a" * 40
        with patch.dict(os.environ, {
            "GITHUB_REPOSITORY": "owner/repo", "GITHUB_RUN_ID": "52", "GITHUB_RUN_ATTEMPT": "2",
            "GITHUB_SHA": source, "GITHUB_SERVER_URL": "https://github.com",
        }), patch.object(main, "api_rows", return_value=[]) as rows, patch.object(main, "gh") as gh, \
                patch.object(main, "summary") as summary:
            with self.assertRaisesRegex(SystemExit, "Re-run all jobs"):
                main.report("bash-launch", source, 1, "incomplete")
            self.assertIn("no validation runner outcome", summary.call_args.args[0])
            with self.assertRaisesRegex(SystemExit, "first attempt"):
                main.report("bash-launch", source, 1, "private")
            main.report("bash-launch", source, 1, "success")
            rows.assert_called_once_with("repos/owner/repo/actions/runs/52/attempts/2/jobs?per_page=100", "jobs")
            gh.assert_not_called()

    def test_private_bash_credit_is_explicit_and_cannot_close_stale_issues(self):
        source = "a" * 40
        for current in (True, False):
            with self.subTest(current=current), patch.dict(os.environ, {
                "GITHUB_REPOSITORY": "owner/repo", "GITHUB_RUN_ID": "52", "GITHUB_RUN_ATTEMPT": "1",
                "GITHUB_SHA": source, "GITHUB_SERVER_URL": "https://github.com",
            }), patch.object(main, "api_rows", return_value=[{"number": 5, "title": main.TITLES["bash-launch"]}]), \
                    patch.object(main, "still_current", return_value=current), patch.object(main, "gh") as gh, \
                    patch.object(main, "summary") as summary, patch.object(main, "REVIEWED_CONTROL_PIN", "b" * 40):
                main.cli(["report", "bash-launch", source, "1", "private"])
                self.assertIn("hosted Bash did not run", summary.call_args.args[0])
                if current:
                    self.assertEqual(gh.call_args.args[:3], ("issue", "close", "5"))
                    self.assertIn(main.private_context(), gh.call_args.args[-1])
                else:
                    gh.assert_not_called()

    def test_partial_rerun_cannot_close_or_reopen_a_newer_main_issue(self):
        source = "b" * 40
        job = {
            "name": f"ios / Validate ios at {source} / unit tests", "conclusion": "failure",
            "steps": [{"name": "Build and test unit scheme", "conclusion": "failure"}], "html_url": "unit-url",
        }
        for result, jobs, evidence in (
            ("success", [], "GitHub reports a successful suite result"),
            ("incomplete", [], "no validation runner outcome in this attempt"),
            ("incomplete", [job], "failed in Build and test unit scheme"),
        ):
            with self.subTest(result=result, jobs=jobs), patch.dict(os.environ, {
                "GITHUB_REPOSITORY": "owner/repo", "GITHUB_RUN_ID": "52", "GITHUB_RUN_ATTEMPT": "2",
                "GITHUB_SHA": "a" * 40, "GITHUB_SERVER_URL": "https://github.com",
            }), patch.object(main, "api_rows", return_value=jobs) as api_rows, \
                    patch.object(main, "still_current") as still_current, patch.object(main, "gh") as gh, \
                    patch.object(main, "summary") as summary:
                main.report("ios", source, 1, result)
                gh.assert_not_called()
                still_current.assert_not_called()
                if result == "success":
                    api_rows.assert_not_called()
                else:
                    api_rows.assert_called_once_with("repos/owner/repo/actions/runs/52/attempts/2/jobs?per_page=100", "jobs")
                text, = summary.call_args.args
                self.assertIn(evidence, text)
                self.assertIn(f"Selected source `{source}`", text)
                self.assertIn("/actions/runs/52/attempts/1", text)
                self.assertIn("/actions/runs/52/attempts/2", text)
                self.assertIn("The main failure issue was not changed", text)

    def test_failed_source_selection_is_not_a_deliberate_handoff(self):
        with patch.dict(os.environ, {
            "GITHUB_REPOSITORY": "owner/repo", "GITHUB_RUN_ID": "52", "GITHUB_RUN_ATTEMPT": "2",
            "GITHUB_SHA": "a" * 40, "GITHUB_SERVER_URL": "https://github.com",
        }), patch.object(main, "api_rows", return_value=[]), patch.object(main, "gh") as gh:
            main.report("ios", "", 2, "incomplete")
            self.assertEqual(gh.call_args.args[:2], ("issue", "create"))
            self.assertIn("Validation did not start", gh.call_args.args[-1])


if __name__ == "__main__":
    unittest.main()
