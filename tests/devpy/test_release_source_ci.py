import base64
import hashlib
import io
import importlib.util
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path
import unittest
import zipfile
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("release_source_ci", ROOT / "scripts/release_source_ci.py")
ci = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ci)
SHA = "a" * 40


def run(run_id=1, number=1, **changes):
    value = {"id": run_id, "run_number": number, "run_attempt": 1,
             "path": ci.WORKFLOW, "head_sha": SHA, "event": "push",
             "head_branch": "main", "status": "completed", "conclusion": "success"}
    return value | changes


def helper_evidence(legacy=False):
    jobs, artifacts, receipts = [], [], {}
    for index, (os, prefix) in enumerate(ci.PLATFORMS.items(), start=1):
        name = f"release helper qualification ({os})"
        jobs.append({
            "name": name if legacy else f"qualify-release-helper / {name}",
            "status": "completed", "conclusion": "success", "run_id": 1, "run_attempt": 2, "head_sha": SHA,
            "steps": [
                {"name": step, "status": "completed", "conclusion": "success",
                 "started_at": "2026-01-01T00:00:10Z", "completed_at": "2026-01-01T00:00:20Z"}
                for step in ("Materialize and qualify candidate release helper", "Upload qualification receipt")
            ],
        })
        artifacts.append({
            "id": index, "name": f"release-helper-qualification-{os}" + ("" if legacy else f"-{index}"),
            "size_in_bytes": 50, "expired": False, "created_at": "2026-01-01T00:00:15Z",
            "workflow_run": {"id": 1, "head_sha": SHA, "head_branch": "main"},
        })
        receipts[index] = {
            "commit": SHA, "result": "passed", "platform": prefix + "fixture", "tests": 4,
            "helper_path": ci.SOURCE_DIGESTS["helper_sha256"],
            **{field: hashlib.sha256(b"fixture").hexdigest() for field in ci.SOURCE_DIGESTS},
        }
    return jobs, artifacts, receipts


def archive(receipt):
    contents = io.BytesIO()
    with zipfile.ZipFile(contents, "w") as zipped:
        zipped.writestr(ci.RECEIPT_FILE, json.dumps(receipt))
    return contents.getvalue()


class Clock:
    def __init__(self):
        self.now = 0
        self.sleeps = []

    def monotonic(self):
        return self.now

    def sleep(self, seconds):
        self.sleeps.append(seconds)
        self.now += seconds


class ReleaseSourceCiTests(unittest.TestCase):
    def qualify_with(self, responses, *, detail=None, deadline=60):
        clock = Clock()
        calls = []
        index = 0

        def api(endpoint, timeout):
            calls.append((endpoint, timeout))
            if "/actions/runs/" in endpoint:
                if isinstance(detail, Exception):
                    raise detail
                return detail if detail is not None else run()
            nonlocal index
            response = responses[min(index, len(responses) - 1)]
            index += 1
            if isinstance(response, Exception):
                raise response
            return response

        with mock.patch.object(ci, "DEADLINE_SECONDS", deadline), mock.patch.object(ci, "_historical_pre_helper", return_value=True):
            result = ci.qualify(SHA, api=api, monotonic=clock.monotonic, sleep=clock.sleep)
        return result, calls, clock

    def test_discovery_pending_then_success_and_output(self):
        pending = run(status="in_progress", conclusion=None)
        result, calls, clock = self.qualify_with([
            {"workflow_runs": []}, {"workflow_runs": [pending]},
            {"workflow_runs": [run(run_id=12, number=8, run_attempt=3)]},
        ], detail=run(run_id=12, number=8, run_attempt=3), deadline=90)
        self.assertEqual(result, (12, 3))
        self.assertEqual(clock.sleeps, [30, 30])
        self.assertEqual(calls[-1][0], "repos/scottopell/phoenix-ide/actions/runs/12")
        self.assertLessEqual(max(timeout for _, timeout in calls), 20)
        self.assertIn("head_sha=" + SHA, calls[0][0])
        self.assertIn("event=push", calls[0][0])
        self.assertIn("per_page=100", calls[0][0])

    def test_missing_run_times_out(self):
        clock = Clock()
        with mock.patch.object(ci, "DEADLINE_SECONDS", 45), self.assertRaisesRegex(ValueError, "timed out"):
            ci.qualify(SHA, api=lambda *_: {"workflow_runs": []}, monotonic=clock.monotonic, sleep=clock.sleep)
        self.assertEqual(clock.sleeps, [30, 15])

    def test_wrong_metadata_is_not_qualified(self):
        for field, value in (("head_sha", "b" * 40), ("path", "other.yml"),
                             ("event", "workflow_dispatch"), ("head_branch", "release")):
            with self.subTest(field=field):
                clock = Clock()
                bad = run(**{field: value})
                with mock.patch.object(ci, "DEADLINE_SECONDS", 1), self.assertRaisesRegex(ValueError, "timed out"):
                    ci.qualify(SHA, api=lambda *_: {"workflow_runs": [bad]},
                               monotonic=clock.monotonic, sleep=clock.sleep)

    def test_malformed_data_and_api_errors_reject(self):
        for payload in (None, {}, {"workflow_runs": {}}, {"workflow_runs": [None]},
                        {"workflow_runs": [run(run_number="one")]},
                        {"workflow_runs": [run(run_attempt=0)]}):
            with self.subTest(payload=payload), self.assertRaises(ValueError):
                self.qualify_with([payload])
        with self.assertRaisesRegex(ValueError, "network"):
            self.qualify_with([ValueError("network failure")])

    def test_terminal_failure_and_cancellation_reject(self):
        for conclusion in ("failure", "cancelled"):
            with self.subTest(conclusion=conclusion), self.assertRaisesRegex(ValueError, "did not succeed"):
                self.qualify_with([{"workflow_runs": [run(conclusion=conclusion)]}])

    def test_latest_run_wins_over_older_success(self):
        older = run(run_id=1, number=2)
        for latest in (run(run_id=2, number=3, conclusion="failure"),
                       run(run_id=2, number=3, status="in_progress", conclusion=None)):
            with self.subTest(latest=latest):
                clock = Clock()
                calls = []
                def api(endpoint, timeout):
                    calls.append(endpoint)
                    return {"workflow_runs": [older, latest]}
                with mock.patch.object(ci, "DEADLINE_SECONDS", 1), self.assertRaises(ValueError):
                    ci.qualify(SHA, api=api, monotonic=clock.monotonic, sleep=clock.sleep)
                self.assertNotIn("/actions/runs/1", calls)

    def test_run_by_id_identity_and_current_attempt_rechecked(self):
        listing = run(run_id=7, number=4, run_attempt=2)
        for changed in (run(run_id=8, number=4, run_attempt=2),
                        run(run_id=7, number=4, run_attempt=1),
                        run(run_id=7, number=4, conclusion="failure")):
            with self.subTest(changed=changed), self.assertRaises(ValueError):
                self.qualify_with([{"workflow_runs": [listing]}], detail=changed)

    def test_exact_attempt_requires_both_helper_jobs_and_their_own_receipts(self):
        listing = run(run_attempt=2)
        for layout, mutation, error in (
            ("legacy", None, None),
            ("reusable", None, None),
            ("reusable", lambda j, a, r: j.pop(), "exact CI helper job for macos-15"),
            ("reusable", lambda j, a, r: j[0].update(conclusion="skipped"), "did not succeed"),
            ("legacy", lambda j, a, r: j[0].update(run_attempt=1), "did not succeed"),
            ("legacy", lambda j, a, r: j[1]["steps"][1].update(conclusion="skipped"), "did not succeed"),
            ("reusable", lambda j, a, r: a.pop(), "matching release helper receipt for macos-15"),
            ("reusable", lambda j, a, r: a[0].update(created_at="2025-12-31T00:00:00Z"), "matching release helper receipt"),
            ("reusable", lambda j, a, r: a[0].update(expired=True), "matching release helper receipt"),
            ("legacy", lambda j, a, r: a[1]["workflow_run"].update(id=3), "matching release helper receipt"),
            ("reusable", lambda j, a, r: a.append(a[0].copy()), "found 2"),
            ("legacy", lambda j, a, r: r[2].update(commit="b" * 40), "does not match"),
            ("legacy", lambda j, a, r: r[1].update(helper_sha256="b" * 64), "does not match"),
            ("reusable", lambda j, a, r: r[1].update(result="failure"), "does not match"),
            ("reusable", lambda j, a, r: r[1].update(platform="macOS-fixture"), "does not match"),
        ):
            jobs, artifacts, receipts = helper_evidence(legacy=layout == "legacy")
            if mutation is not None:
                mutation(jobs, artifacts, receipts)
            requests = []

            def api(endpoint, timeout):
                requests.append(endpoint)
                if "/attempts/" in endpoint:
                    self.assertIn("/runs/1/attempts/2/jobs?", endpoint)
                    return {"jobs": jobs, "total_count": len(jobs)}
                if "/runs/1/artifacts?" in endpoint:
                    return {"artifacts": artifacts, "total_count": len(artifacts)}
                if endpoint.endswith("/runs/1"):
                    return listing
                return {"workflow_runs": [listing]}

            def download(endpoint, timeout):
                index = int(endpoint.split("/")[-2])
                return archive(receipts[index])

            with self.subTest(layout=layout, error=error), mock.patch.object(ci, "_git") as git:
                git.side_effect = lambda *args, **kw: mock.Mock(returncode=1, stdout=b"fixture")
                if error is not None:
                    with self.assertRaisesRegex(ValueError, error):
                        ci.qualify(SHA, api=api, download=download)
                else:
                    self.assertEqual((1, 2), ci.qualify(SHA, api=api, download=download))
                    self.assertTrue(requests[-1].endswith("/runs/1"))

    def test_only_ancestors_of_pre_helper_main_are_exempt(self):
        with mock.patch.object(ci, "_git") as git:
            for code in (0, 1, 128):
                git.return_value = mock.Mock(returncode=code)
                if code == 128:
                    with self.assertRaisesRegex(ValueError, "main history"):
                        ci._historical_pre_helper(SHA)
                else:
                    self.assertEqual(code == 0, ci._historical_pre_helper(SHA))
                git.assert_called_with("merge-base", "--is-ancestor", SHA, ci.FIRST_HELPER_CI + "^", check=False)

    def test_cli_prints_only_qualification_values(self):
        output = []
        with mock.patch.object(ci, "qualify", return_value=(42, 2)), mock.patch("builtins.print", side_effect=output.append):
            ci.main([SHA])
        self.assertEqual(output, ["qualification_ci_run=42", "qualification_ci_attempt=2"])

    def test_invalid_sha_and_argument_shape(self):
        for sha in ("A" * 40, "a" * 39, "a" * 41, "g" * 40, ""):
            with self.subTest(sha=sha), self.assertRaisesRegex(ValueError, "SHA"):
                ci.qualify(sha)
        for args in ([], [SHA, SHA]):
            with self.subTest(args=args), self.assertRaisesRegex(ValueError, "usage"):
                ci.main(args)

    def test_api_uses_authenticated_gh_and_json(self):
        completed = mock.Mock(stdout=b'{"ok": true}')
        with mock.patch.object(ci.subprocess, "run", return_value=completed) as launch:
            self.assertEqual(ci._api("repos/example", 9), {"ok": True})
        args, kwargs = launch.call_args
        self.assertEqual(args[0], ["gh", "api", "repos/example"])
        self.assertEqual(kwargs["timeout"], 9)
        self.assertTrue(kwargs["check"])


class WorkflowBoundaryTests(unittest.TestCase):
    workflow = (ROOT / ".github/workflows/release.yml").read_text()
    gate = workflow.split("  gate:\n", 1)[1].split("  tag-release:\n", 1)[0]
    step = gate.split("      - name: Qualify exact ordinary release source CI\n", 1)[1].split("      - name:", 1)[0]

    def test_actual_condition_selects_only_admitted_ordinary_releases(self):
        condition = re.search(r"^        if: (.+)$", self.step, re.M).group(1)
        for release in ("true", "false"):
            for event in ("push", "workflow_dispatch"):
                for operation in ("", "retry-release", "release-frozen-rc7", "release-frozen-rc8",
                                  "prepare-main", "prepare-frozen-rc8", "prepare-frozen-rc9",
                                  "prepare-incident-237100-arm64", "prepare-incident-237100-linux-x86_64"):
                    expression = condition.replace("steps.ver.outputs.release", repr(release)).replace(
                        "github.event_name", repr(event)).replace("inputs.operation", repr(operation))
                    expression = expression.replace("&&", " and ").replace("||", " or ")
                    actual = eval(expression, {"__builtins__": {}})
                    self.assertEqual(actual, release == "true" and (event == "push" or operation == "retry-release"))

    def test_actual_command_qualifies_exact_source_and_fails_without_outputs(self):
        command = re.search(r"^        run: (.+)$", self.step, re.M).group(1)
        for result_kind in ("success", "CI failure", "missing receipt"):
            success = result_kind == "success"
            with self.subTest(result=result_kind), tempfile.TemporaryDirectory() as directory:
                tmp = Path(directory)
                gh = tmp / "gh"
                gh.write_text("#!" + sys.executable + "\n" +
                              "import base64, json, os, sys\n" +
                              "assert os.environ['GH_TOKEN'] == 'fixture-token'\n" +
                              "assert sys.argv[1] == 'api'\n" +
                              "value = json.loads(os.environ['RUN_JSON'])\n" +
                              "path = sys.argv[2]\n" +
                              "if '/attempts/2/jobs?' in path: print(os.environ['JOBS_JSON'])\n" +
                              "elif '/runs/1/artifacts?' in path: print(os.environ['ARTIFACTS_JSON'])\n" +
                              "elif path.endswith('/zip'): sys.stdout.buffer.write(base64.b64decode(os.environ['ZIP_' + path.split('/')[-2]]))\n" +
                              "elif path.endswith('/runs/1'): print(json.dumps(value))\n" +
                              "else: print(json.dumps({'workflow_runs': [value]}))\n")
                gh.chmod(0o755)
                git = tmp / "git"
                git.write_text("#!/bin/bash\ncase $1 in merge-base) exit 1 ;; show) printf fixture ;; *) exit 2 ;; esac\n")
                git.chmod(0o755)
                jobs, artifacts, receipts = helper_evidence()
                if result_kind == "missing receipt":
                    artifacts.pop()
                output = tmp / "output"
                value = run(run_attempt=2, conclusion="failure" if result_kind == "CI failure" else "success")
                result = subprocess.run(["bash", "-e", "-c", command], cwd=ROOT, text=True,
                    capture_output=True, env=dict(os.environ, PATH=str(tmp)+os.pathsep+os.environ["PATH"],
                    GH_TOKEN="fixture-token", SOURCE_COMMIT=SHA, GITHUB_OUTPUT=str(output), RUN_JSON=json.dumps(value),
                    JOBS_JSON=json.dumps({"jobs": jobs, "total_count": len(jobs)}),
                    ARTIFACTS_JSON=json.dumps({"artifacts": artifacts, "total_count": len(artifacts)}),
                    **{f"ZIP_{i}": base64.b64encode(archive(receipt)).decode() for i, receipt in receipts.items()}),
                    timeout=10)
                self.assertEqual(result.returncode == 0, success, result.stderr)
                self.assertEqual(output.read_text(), "qualification_ci_run=1\nqualification_ci_attempt=2\n" if success else "")

    def test_later_cargo_push_cannot_replace_a_pending_version_bump(self):
        self.assertRegex(self.workflow, r"(?m)^concurrency:\n(?:  .*\n)*  queue: max$")

    def test_gate_owns_qualification_before_any_mutation_job(self):
        self.assertIn("actions: read", self.gate)
        self.assertNotIn("contents: write", self.gate)
        self.assertIn("timeout-minutes: 65", self.gate)
        self.assertIn("timeout-minutes: 61", self.step)
        self.assertIn("GH_TOKEN: ${{ github.token }}", self.step)
        self.assertIn("SOURCE_COMMIT: ${{ steps.ver.outputs.commit }}", self.step)
        tag_job = self.workflow.split("  tag-release:\n", 1)[1].split("  build-linux:\n", 1)[0]
        self.assertIn("needs: gate", tag_job)
        self.assertIn("if: needs.gate.outputs.create_tag == 'true'", tag_job)
        self.assertNotIn("always()", tag_job)
        self.assertNotIn("continue-on-error", self.gate)
        for job in ("build-linux", "build-macos", "publish"):
            section = self.workflow.split("  " + job + ":\n", 1)[1]
            self.assertIn("needs.gate.result == 'success'", section.split("steps:", 1)[0])


class LinuxReleaseBaselineTests(unittest.TestCase):
    def test_linux_native_baseline_exists_before_cache_and_excludes_native_objects(self):
        workflow = (ROOT / ".github/workflows/release.yml").read_text()
        linux = workflow.split("  build-linux:\n", 1)[1].split("  build-", 1)[0]
        self.assertIn("runner: ubuntu-24.04\n            target: x86_64-unknown-linux-musl", linux)
        self.assertNotIn("runner: ubuntu-latest", linux)
        self.assertIn("runner: ubuntu-24.04-arm", linux)
        cache = linux.index("- uses: Swatinem/rust-cache@")
        for variable in ("CFLAGS_x86_64_unknown_linux_musl", "CXXFLAGS_x86_64_unknown_linux_musl"):
            self.assertIn(variable + ": -march=x86-64 -mtune=generic", linux[:cache])
        self.assertIn("cache-targets: false", linux[cache:].split("- run:", 1)[0])
        self.assertNotIn("CFLAGS:", linux)
        self.assertNotIn("CXXFLAGS:", linux)


if __name__ == "__main__":
    unittest.main()
