#!/usr/bin/env python3
"""Plan immutable main pushes and report the outcome of each serialized suite."""

import json
import os
import re
import subprocess
import sys

from apple_ci_impact import ROOT, SUITES, compare

TITLES = {
    "macos-app": "macOS app failing on main",
    "native-launchd": "Native launchd restart failing on main",
    "bash-launch": "macOS Bash launch failing on main",
    "helper": "Release helper qualification failing on main",
    "ios": "iOS simulator CI failing on main",
}
SHA = re.compile(r"[0-9a-f]{40}")


def select(before, after):
    affected = compare(before, after).suites
    return [suite for suite in SUITES if suite in affected]


def git(*args):
    return subprocess.run(["git", *args], cwd=ROOT, text=True, capture_output=True, timeout=90, check=True).stdout.strip()


def still_current(suite, source, trigger):
    # The source checkout and the workflow definition may come from different commits.
    # In that case no success may close an issue for a recipe that has since changed.
    git("fetch", "--no-tags", "origin", "refs/heads/main")
    live = git("rev-parse", "FETCH_HEAD")
    try:
        git("merge-base", "--is-ancestor", source, live)
        git("merge-base", "--is-ancestor", trigger, source)
    except subprocess.CalledProcessError:
        return False
    recipe = compare(trigger, source)
    current = compare(source, live)
    # Only the workflow definitions come from the trigger; application inputs
    # may change freely before acquiring the serialized slot.
    recipe_paths = ["apple-main.yml", "apple-main-suite.yml", {
        "macos-app": "macos-app.yml", "native-launchd": "macos-app.yml", "bash-launch": "bash-launch.yml",
        "helper": "release-helper.yml", "ios": "ios.yml",
    }[suite]]
    return recipe.complete and current.complete and suite not in current.suites and not git(
        "diff", "--name-only", trigger, source, "--", *(f".github/workflows/{p}" for p in recipe_paths),
    )


def describe(suite, source, jobs):
    if not source:
        return "Validation did not start: the Linux job could not resolve main."
    prefix = f"{suite} / Validate {suite} at {source} / "
    relevant = [job for job in jobs if job["name"].startswith(prefix) and job["conclusion"] != "skipped"]
    if not relevant:
        return "Validation did not start or GitHub has not recorded a runner outcome."
    lines = []
    for job in relevant:
        outcome = job["conclusion"] or job["status"]
        if outcome == "success":
            continue
        # Name the failed step rather than guessing that setup, upload, or test
        # infrastructure errors were failed test assertions.
        failed = [step["name"] for step in job.get("steps", []) if step["conclusion"] == "failure"]
        name = job["name"].removeprefix(prefix)
        if outcome == "failure" and failed:
            lines.append(f"- {name}: failed in {', '.join(failed)} — {job['html_url']}")
        else:
            lines.append(f"- {name}: no completed validation ({outcome}); check runner or cancellation details — {job['html_url']}")
    return "\n".join(lines) or "Validation did not finish; inspect the workflow jobs."


def gh(*args):
    return subprocess.run(["gh", *args], text=True, capture_output=True, timeout=90, check=True).stdout


def api_rows(endpoint, field=None):
    pages = json.loads(gh("api", "--paginate", "--slurp", endpoint))
    return [row for page in pages for row in (page if field is None else page[field])]


def report(suite, source, result):
    repo = os.environ["GITHUB_REPOSITORY"]
    run_id = int(os.environ["GITHUB_RUN_ID"])
    attempt = int(os.environ["GITHUB_RUN_ATTEMPT"])
    trigger = os.environ["GITHUB_SHA"]
    run_url = f"{os.environ['GITHUB_SERVER_URL']}/{repo}/actions/runs/{run_id}/attempts/{attempt}"
    title = TITLES[suite]
    issues = api_rows(f"repos/{repo}/issues?state=open&per_page=100")
    number = next((row["number"] for row in issues if row["title"] == title and "pull_request" not in row), None)
    identity = f"Tested source `{source}`" if source else f"Push `{trigger}`; source not resolved"
    if result == "success":
        if number is not None and still_current(suite, source, trigger):
            gh("issue", "close", str(number), "--repo", repo, "--comment", f"Green again. {identity}: {run_url}")
        return
    jobs = api_rows(f"repos/{repo}/actions/runs/{run_id}/attempts/{attempt}/jobs?per_page=100", "jobs") if source else []
    detail = describe(suite, source, jobs)
    body = f"{identity}: {run_url}\n\n{detail}"
    if number is None:
        gh("issue", "create", "--repo", repo, "--title", title, "--body", body)
    else:
        gh("issue", "comment", str(number), "--repo", repo, "--body", body)


if __name__ == "__main__":
    match sys.argv[1:]:
        case ["select", before, after]:
            print("suites=" + json.dumps(select(before, after)))
        case ["report", suite, source, result] if suite in TITLES and (not source or SHA.fullmatch(source)):
            report(suite, source, result)
        case _:
            raise SystemExit("usage: apple_ci_main.py select BEFORE AFTER | report SUITE SOURCE RESULT")
