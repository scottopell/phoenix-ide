#!/usr/bin/env python3
"""Wait for successful main-branch source CI for an exact commit."""

import hashlib
import io
import json
import re
import subprocess
import sys
import time
import urllib.parse
import zipfile
from datetime import datetime

REPOSITORY = "scottopell/phoenix-ide"
WORKFLOW = ".github/workflows/ci.yml"
DEADLINE_SECONDS = 3600
POLL_SECONDS = 30
API_TIMEOUT_SECONDS = 20
FIRST_HELPER_CI = "e1d0997e19501c0d7d42dab9c3613b5c19298d29"
PLATFORMS = {"ubuntu-latest": "Linux-", "macos-15": "macOS-"}
RECEIPT_FILE = "release-helper-qualification.json"
RECEIPT_LIMIT = 64 * 1024
SOURCE_DIGESTS = {
    "helper_sha256": "scripts/launchd_deploy_helper.py",
    "materializer_sha256": "dev.py",
    "qualification_harness_sha256": "tests/integration/qualify_release_helper.py",
    "suite_sha256": "tests/devpy/test_simple_launchd_helper.py",
}


def _gh(endpoint, timeout):
    try:
        return subprocess.run(
            ["gh", "api", endpoint], capture_output=True, check=True, timeout=timeout,
        ).stdout
    except (subprocess.SubprocessError, OSError) as error:
        raise ValueError(f"GitHub Actions API request failed: {error}") from error


def _api(endpoint, timeout):
    try:
        return json.loads(_gh(endpoint, timeout))
    except (UnicodeError, json.JSONDecodeError) as error:
        raise ValueError("malformed GitHub Actions API response") from error


def _exact_run(run, sha):
    return (run.get("path") == WORKFLOW and run.get("head_sha") == sha
            and run.get("event") == "push" and run.get("head_branch") == "main")


def _positive_int(value, name):
    if type(value) is not int or value < 1:
        raise ValueError(f"malformed GitHub Actions run: invalid {name}")
    return value


def _git(*args, check=True):
    try:
        return subprocess.run(["git", *args], capture_output=True, check=check, timeout=20)
    except (subprocess.SubprocessError, OSError) as error:
        raise ValueError(f"cannot read exact release source: {error}") from error


def _historical_pre_helper(sha):
    result = _git("merge-base", "--is-ancestor", sha, f"{FIRST_HELPER_CI}^", check=False)
    if result.returncode not in (0, 1):
        raise ValueError("cannot resolve main history for release helper qualification")
    return result.returncode == 0


def _collection(request, endpoint, field):
    records = []
    page = 1
    while True:
        data = request(f"{endpoint}?per_page=100&page={page}")
        if not isinstance(data, dict) or not isinstance(data.get(field), list):
            raise ValueError(f"malformed GitHub Actions {field} response")
        total = data.get("total_count")
        chunk = data[field]
        if (type(total) is not int or not all(isinstance(item, dict) for item in chunk)
                or total < len(records) + len(chunk)):
            raise ValueError(f"malformed GitHub Actions {field} response")
        records.extend(chunk)
        if total == len(records):
            return records
        if not chunk:
            raise ValueError(f"incomplete GitHub Actions {field} response")
        page += 1


def _timestamp(value):
    if not isinstance(value, str) or not re.fullmatch(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ", value):
        raise ValueError("missing or malformed GitHub Actions timestamp")
    return datetime.fromisoformat(value.replace("Z", "+00:00"))


def _one(matches, description):
    matches = list(matches)
    if len(matches) != 1:
        raise ValueError(f"expected exactly one {description}; found {len(matches)}")
    return matches[0]


def _helper_job_upload(jobs, os, sha, run_id, attempt):
    name = f"release helper qualification ({os})"
    job = _one((job for job in jobs if job.get("name") in (name, f"qualify-release-helper / {name}")),
               f"exact CI helper job for {os}")
    if (job.get("run_id") != run_id or job.get("run_attempt") != attempt
            or job.get("head_sha") != sha or job.get("status") != "completed"
            or job.get("conclusion") != "success"):
        raise ValueError(f"exact CI helper job for {os} did not succeed")
    steps = job.get("steps")
    if not isinstance(steps, list) or not all(isinstance(step, dict) for step in steps):
        raise ValueError(f"unreadable CI helper steps for {os}")
    for name in ("Materialize and qualify candidate release helper", "Upload qualification receipt"):
        step = _one((step for step in steps if step.get("name") == name), f"helper step {name!r} for {os}")
        if step.get("status") != "completed" or step.get("conclusion") != "success":
            raise ValueError(f"helper step {name!r} for {os} did not succeed")
    return _timestamp(step.get("started_at")), _timestamp(step.get("completed_at"))


def _matching_artifact(artifact, os, sha, run_id, attempt, upload):
    # A partial rerun's attempt includes retained jobs. Their actual upload times
    # bind the receipt even when GitHub reports the new attempt number on the job.
    name = artifact.get("name")
    if not isinstance(name, str):
        return False
    match = re.fullmatch(rf"release-helper-qualification-{os}(?:-([1-9][0-9]*))?", name)
    if not match or (match[1] and int(match[1]) > attempt):
        return False
    run = artifact.get("workflow_run")
    return (artifact.get("expired") is False and isinstance(run, dict)
            and run.get("id") == run_id and run.get("head_sha") == sha and run.get("head_branch") == "main"
            and upload[0] <= _timestamp(artifact.get("created_at")) <= upload[1])


def _check_receipt(archive, os, expected):
    try:
        if len(archive) > RECEIPT_LIMIT:
            raise ValueError("helper receipt archive is too large")
        with zipfile.ZipFile(io.BytesIO(archive)) as zipped:
            if zipped.namelist() != [RECEIPT_FILE] or zipped.getinfo(RECEIPT_FILE).file_size > RECEIPT_LIMIT:
                raise ValueError("unexpected helper receipt archive contents")
            receipt = json.loads(zipped.read(RECEIPT_FILE))
    except (zipfile.BadZipFile, ValueError, RuntimeError) as error:
        raise ValueError(f"invalid release helper receipt archive for {os}") from error
    if (not isinstance(receipt, dict) or any(receipt.get(key) != value for key, value in expected.items())
            or not isinstance(receipt.get("platform"), str) or not receipt["platform"].startswith(PLATFORMS[os])
            or receipt.get("result") != "passed"):
        raise ValueError(f"release helper receipt does not match successful exact source qualification for {os}")
    _positive_int(receipt.get("tests"), "helper receipt tests")


def _verify_helpers(sha, run_id, attempt, request, download):
    jobs = _collection(request, f"repos/{REPOSITORY}/actions/runs/{run_id}/attempts/{attempt}/jobs", "jobs")
    uploads = {os: _helper_job_upload(jobs, os, sha, run_id, attempt) for os in PLATFORMS}
    artifacts = _collection(request, f"repos/{REPOSITORY}/actions/runs/{run_id}/artifacts", "artifacts")
    expected = {field: hashlib.sha256(_git("show", f"{sha}:{path}").stdout).hexdigest()
                for field, path in SOURCE_DIGESTS.items()}
    expected.update(commit=sha, helper_path=SOURCE_DIGESTS["helper_sha256"])
    for os, upload in uploads.items():
        artifact = _one((artifact for artifact in artifacts
                         if _matching_artifact(artifact, os, sha, run_id, attempt, upload)),
                        f"matching release helper receipt for {os}")
        artifact_id = _positive_int(artifact.get("id"), "artifact id")
        if _positive_int(artifact.get("size_in_bytes"), "artifact size") > RECEIPT_LIMIT:
            raise ValueError(f"release helper receipt artifact for {os} is too large")
        _check_receipt(download(f"repos/{REPOSITORY}/actions/artifacts/{artifact_id}/zip"), os, expected)


def qualify(sha, *, api=None, download=None, monotonic=time.monotonic, sleep=time.sleep):
    if not isinstance(sha, str) or re.fullmatch(r"[0-9a-f]{40}", sha) is None:
        raise ValueError("commit SHA must be exactly 40 lowercase hexadecimal characters")
    api = api or _api
    download = download or _gh
    query = urllib.parse.urlencode({"head_sha": sha, "event": "push", "per_page": 100})
    endpoint = f"repos/{REPOSITORY}/actions/workflows/ci.yml/runs?{query}"
    deadline = monotonic() + DEADLINE_SECONDS

    def bounded(fetch, path):
        remaining = deadline - monotonic()
        if remaining <= 0:
            raise ValueError("timed out waiting for exact source CI run")
        result = fetch(path, min(API_TIMEOUT_SECONDS, remaining))
        if monotonic() >= deadline:
            raise ValueError("timed out waiting for exact source CI run")
        return result

    while True:
        payload = bounded(api, endpoint)
        if not isinstance(payload, dict) or not isinstance(payload.get("workflow_runs"), list):
            raise ValueError("malformed GitHub Actions workflow-runs response")
        runs = payload["workflow_runs"]
        if any(not isinstance(run, dict) for run in runs):
            raise ValueError("malformed GitHub Actions workflow run")
        matching = [run for run in runs if _exact_run(run, sha)]
        if matching:
            for run in matching:
                _positive_int(run.get("run_number"), "run_number")
                _positive_int(run.get("id"), "id")
            latest = max(matching, key=lambda run: run["run_number"])
            status = latest.get("status")
            if status == "completed":
                if latest.get("conclusion") != "success":
                    raise ValueError("latest exact source CI run did not succeed")
                run_id = latest["id"]
                attempt = _positive_int(latest.get("run_attempt"), "run_attempt")
                if not _historical_pre_helper(sha):
                    _verify_helpers(sha, run_id, attempt, lambda path: bounded(api, path),
                                    lambda path: bounded(download, path))
                verified = bounded(api, f"repos/{REPOSITORY}/actions/runs/{run_id}")
                if not isinstance(verified, dict):
                    raise ValueError("malformed GitHub Actions run response")
                for key in ("id", "run_number", "head_sha", "path", "event", "head_branch", "run_attempt", "status", "conclusion"):
                    if verified.get(key) != latest.get(key):
                        raise ValueError(f"GitHub Actions run identity changed: {key}")
                if not _exact_run(verified, sha) or verified.get("status") != "completed" or verified.get("conclusion") != "success":
                    raise ValueError("exact source CI run is no longer successful")
                return run_id, attempt
            if status not in ("queued", "in_progress", "pending", "requested", "waiting"):
                raise ValueError("latest exact source CI run has an invalid status")
        remaining = deadline - monotonic()
        if remaining <= 0:
            raise ValueError("timed out waiting for exact source CI run")
        sleep(min(POLL_SECONDS, remaining))


def main(argv):
    if len(argv) != 1:
        raise ValueError("usage: release_source_ci.py <40-character-lowercase-commit-sha>")
    run_id, attempt = qualify(argv[0])
    print(f"qualification_ci_run={run_id}")
    print(f"qualification_ci_attempt={attempt}")


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except ValueError as error:
        print(str(error), file=sys.stderr)
        raise SystemExit(1) from error

__all__ = ["qualify", "main"]
