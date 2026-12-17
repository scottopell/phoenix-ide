#!/usr/bin/env python3
"""Plan, resolve, and report each serialized Apple suite on main."""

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
SUITE_WORKFLOWS = {
    "macos-app": "macos-app.yml",
    "native-launchd": "macos-app.yml",
    "bash-launch": "bash-launch.yml",
    "helper": "release-helper.yml",
    "ios": "ios.yml",
}


def select(before, after):
    affected = compare(before, after).suites
    return [suite for suite in SUITES if suite in affected]


def git(*args):
    return subprocess.run(["git", *args], cwd=ROOT, text=True, capture_output=True, timeout=90, check=True).stdout.strip()


def fetch_main():
    git("fetch", "--no-tags", "origin", "refs/heads/main")
    source = git("rev-parse", "FETCH_HEAD")
    if not SHA.fullmatch(source):
        raise ValueError(f"Expected a full commit SHA from main, got {source!r}")
    return source


def recipe_changed(suite, trigger, source):
    recipe_paths = ("apple-main.yml", "apple-main-suite.yml", SUITE_WORKFLOWS[suite])
    return bool(git(
        "diff", "--name-only", "--no-renames", trigger, source, "--",
        *(f".github/workflows/{path}" for path in recipe_paths),
    ))


def resolve_source(suite, trigger, repo):
    source = fetch_main()
    if recipe_changed(suite, trigger, source):
        gh("workflow", "run", "apple-main.yml", "--repo", repo, "--ref", "main", "-f", f"suite={suite}")
        return None
    return source


def still_current(suite, source, trigger):
    live = fetch_main()
    try:
        git("merge-base", "--is-ancestor", source, live)
        git("merge-base", "--is-ancestor", trigger, source)
    except subprocess.CalledProcessError:
        return False
    current = compare(source, live)
    return current.complete and suite not in current.suites and not recipe_changed(suite, trigger, source)


def describe(suite, source, jobs):
    if not source:
        return "Validation did not start: the Linux job did not select a main commit or dispatch a replacement."
    prefix = f"{suite} / Validate {suite} at {source} / "
    relevant = [job for job in jobs if job["name"].startswith(prefix) and job["conclusion"] != "skipped"]
    if not relevant:
        return "GitHub recorded no validation runner outcome in this attempt."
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
    return subprocess.run(["gh", *args], text=True, stdout=subprocess.PIPE, timeout=90, check=True).stdout


def api_rows(endpoint, field=None):
    pages = json.loads(gh("api", "--paginate", "--slurp", endpoint))
    return [row for page in pages for row in (page if field is None else page[field])]


def summary(text):
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as step_summary:
        step_summary.write(text + "\n")


def report(suite, source, source_attempt, result):
    repo = os.environ["GITHUB_REPOSITORY"]
    run_id = int(os.environ["GITHUB_RUN_ID"])
    attempt = int(os.environ["GITHUB_RUN_ATTEMPT"])
    trigger = os.environ["GITHUB_SHA"]
    run_url = f"{os.environ['GITHUB_SERVER_URL']}/{repo}/actions/runs/{run_id}"
    attempt_url = f"{run_url}/attempts/{attempt}"
    identity = f"Selected source `{source}`" if source else f"Trigger `{trigger}`; source not resolved"
    if result == "success":
        detail = "GitHub reports a successful suite result."
    else:
        jobs = api_rows(f"repos/{repo}/actions/runs/{run_id}/attempts/{attempt}/jobs?per_page=100", "jobs") if source else []
        detail = describe(suite, source, jobs)
    body = f"{identity}: {attempt_url}\n\n{detail}"
    if source_attempt != attempt:
        provenance = (
            f"Source selection ran in [attempt {source_attempt}]({run_url}/attempts/{source_attempt}), not this attempt."
            if source_attempt is not None else "Source selection did not record an attempt."
        )
        summary(f"{body}\n\n{provenance} The main failure issue was not changed.")
        return

    title = TITLES[suite]
    issues = api_rows(f"repos/{repo}/issues?state=open&per_page=100")
    number = next((row["number"] for row in issues if row["title"] == title and "pull_request" not in row), None)
    if result == "success":
        if number is not None and source and still_current(suite, source, trigger):
            gh("issue", "close", str(number), "--repo", repo, "--comment", f"Green again. {identity}: {attempt_url}")
        return
    if number is None:
        gh("issue", "create", "--repo", repo, "--title", title, "--body", body)
    else:
        gh("issue", "comment", str(number), "--repo", repo, "--body", body)


def cli(args):
    match args:
        case ["select", before, after]:
            print("suites=" + json.dumps(select(before, after)))
        case ["select-suite", suite] if suite in TITLES:
            print("suites=" + json.dumps([suite]))
        case ["resolve-source", suite] if suite in TITLES:
            source = resolve_source(suite, os.environ["GITHUB_SHA"], os.environ["GITHUB_REPOSITORY"])
            if source is None:
                print("handed_off=true")
                summary(f"The `{suite}` workflow recipe changed. Dispatched Apple Main on main for this suite.")
            else:
                print(f"sha={source}")
                summary(f"Validating main at `{source}`")
        case ["report", suite, source, source_attempt, result] if (
            suite in TITLES and (not source or SHA.fullmatch(source)) and result in {"success", "incomplete"}
        ):
            report(suite, source, int(source_attempt) if source_attempt else None, result)
        case _:
            raise SystemExit(
                "usage: apple_ci_main.py select BEFORE AFTER | select-suite SUITE | resolve-source SUITE"
                " | report SUITE SOURCE SOURCE_ATTEMPT RESULT"
            )


if __name__ == "__main__":
    cli(sys.argv[1:])
