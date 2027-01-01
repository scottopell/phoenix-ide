#!/usr/bin/env python3
"""Plan, resolve, and report each serialized Apple suite on main."""

import hashlib
import json
import os
import re
import stat
import subprocess
import sys
import time
from datetime import datetime

from apple_ci_impact import BASH_CONTROL_PIN_PATH, ROOT, SUITES, compare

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


# Any change to the hosted suite requires a fresh parity review, even on the same private pin.
REVIEWED_BASH_RECIPE = "ca7f1271772dd436eb10b09a5bb8b49aa417b1d75b7865ad418746a143027dc9"
PUBLIC_REPO = "scottopell/phoenix-ide"
PUBLIC_REPO_ID = 1152151096
SCOTT_ID = 996472
ROUTE_BUDGET = 28 * 60  # Leave checkout and output time inside the 30-minute job.
INITIAL_ABSENCE_GRACE = 4 * 60
POLL_SECONDS = 90
STATUS_PAGE_LIMIT = 5
MAIN_REF = "refs/heads/main"
PRIVATE_PENDING = re.compile(r"Waiting for private suite|Private suite running \(run [1-9][0-9]*\)")
STATUS_PROOF_FIELDS = ("id", "context", "state", "description", "created_at")


def read_control_pin(root):
    path = root / BASH_CONTROL_PIN_PATH
    try:
        mode = path.lstat().st_mode
        if not stat.S_ISREG(mode) or mode & 0o111:
            return ""
        with path.open("rb") as stream:
            raw = stream.read(42)
    except OSError:
        return ""
    return raw[:40].decode("ascii") if re.fullmatch(rb"[0-9a-f]{40}\n?", raw) else ""


REVIEWED_CONTROL_PIN = read_control_pin(ROOT)


def private_context():
    # This is a private controller commit, NOT an ancestor of the public source.
    return f"Private Mac CI / phoenix-main @ {REVIEWED_CONTROL_PIN}"


def _scott(actor):
    return (isinstance(actor, dict) and type(actor.get("id")) is int
            and actor["id"] == SCOTT_ID and actor.get("login") == "scottopell")


def _instant(value):
    if not re.fullmatch(r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]{1,6})?Z", value):
        raise ValueError("Expected a GitHub UTC timestamp")
    return datetime.fromisoformat(value)


def _request_timeout(deadline):
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise TimeoutError("Private routing deadline reached")
    return min(30, remaining)


def _public_get(path, deadline):
    return json.loads(gh("api", "--method", "GET", f"repos/{PUBLIC_REPO}{path}",
                         "-H", "Cache-Control: no-cache", "-H", "Pragma: no-cache",
                         "-H", "X-GitHub-Api-Version: 2022-11-28",
                         timeout=_request_timeout(deadline)))


def _public_repository(deadline):
    repository = _public_get("", deadline)
    return (isinstance(repository, dict) and type(repository.get("id")) is int
            and repository["id"] == PUBLIC_REPO_ID)


def _positive_id(value):
    return type(value) is int and value > 0


def _main_activity(source, before, deadline):
    # A second row detects a tie for the newest main activity.
    activity = _public_get("/activity?ref=refs%2Fheads%2Fmain&direction=desc&per_page=2", deadline)
    if not isinstance(activity, list) or not 1 <= len(activity) <= 2:
        return None
    latest = activity[0]
    if not isinstance(latest, dict):
        return None
    if (not _positive_id(latest.get("id")) or latest.get("ref") != MAIN_REF
            or latest.get("before") != before or latest.get("after") != source
            or latest.get("activity_type") != "pr_merge"
            or not _scott(latest.get("actor"))):
        return None
    merged = _instant(latest["timestamp"])
    if len(activity) == 2 and _instant(activity[1]["timestamp"]) >= merged:
        return None
    return latest, merged


def _same_activity(left, right):
    return all(left.get(key) == right.get(key)
               for key in ("id", "ref", "before", "after", "activity_type", "actor", "timestamp"))


def _context_statuses(source, deadline, *, combined=False):
    endpoint = "status" if combined else "statuses"
    context = private_context().casefold()
    matches, seen_ids = [], set()
    total = None
    for page_number in range(1, STATUS_PAGE_LIMIT + 1):
        page = _public_get(f"/commits/{source}/{endpoint}?per_page=100&page={page_number}", deadline)
        if combined:
            if not isinstance(page, dict) or page.get("sha") != source:
                raise ValueError("Unexpected combined status SHA")
            count = page.get("total_count")
            if type(count) is not int or count < 0 or (total is not None and count != total):
                raise ValueError("Inconsistent combined status count")
            total = count
            page = page["statuses"]
        if not isinstance(page, list) or len(page) > 100:
            raise ValueError("Malformed status page")
        for row in page:
            if not isinstance(row, dict) or not _positive_id(row.get("id")) or row["id"] in seen_ids:
                raise ValueError("Invalid or repeated status ID")
            seen_ids.add(row["id"])
            label = row.get("context")
            if not isinstance(label, str) or not label:
                raise ValueError("Invalid status context")
            # GitHub treats contexts as case-insensitive. Variants can shadow a
            # row, but cannot themselves prove the exact reviewed context.
            if label.casefold() == context:
                matches.append(row)
        if len(page) < 100:
            if combined and total != len(seen_ids):
                raise ValueError("Incomplete combined status pages")
            return matches
    raise ValueError("Status pagination limit reached")


def _latest_individual_status(source, deadline):
    rows = _context_statuses(source, deadline)
    if not rows:
        return None
    latest = rows[0]  # GitHub returns status history newest first.
    created = _instant(latest["created_at"])
    if any(_instant(row["created_at"]) >= created for row in rows[1:]):
        raise ValueError("Ambiguous newest status timestamp")
    return latest


def _same_status(left, right):
    return all(left[key] == right[key] for key in STATUS_PROOF_FIELDS)


def _private_evidence(source, before, deadline):
    if not _public_repository(deadline):
        return "hosted"
    snapshot = _main_activity(source, before, deadline)
    if snapshot is None:
        return "hosted"
    latest, merged = snapshot

    candidate = _latest_individual_status(source, deadline)
    if candidate is None:
        return "absent"
    if (candidate["context"] != private_context() or not _scott(candidate.get("creator"))
            or _instant(candidate["created_at"]) <= merged or _instant(candidate["created_at"]).timestamp() > time.time()):
        return "hosted"
    description = candidate.get("description")
    if candidate.get("state") == "pending":
        # Pending is a reason to poll, not evidence that this activity passed.
        return candidate if isinstance(description, str) and PRIVATE_PENDING.fullmatch(description) else "hosted"
    if candidate.get("state") != "success" or description != f"Private suite passed (activity {latest['id']})":
        return "hosted"

    # Only a candidate pass warrants the extra reads. Combined status omits
    # creator; authenticate it via the individual list, then reread that list
    # after the potentially slow main ref checks to catch replacement.
    combined = _context_statuses(source, deadline, combined=True)
    if len(combined) != 1 or not _same_status(candidate, combined[0]):
        return "hosted"

    # Verify the same repository and merge, and confirm main via REST
    # and a fresh fetch, not the local checkout's possibly stale branch ref.
    if not _public_repository(deadline):
        return "hosted"
    verify = _main_activity(source, before, deadline)
    if verify is None or not _same_activity(latest, verify[0]):
        return "hosted"
    live_ref = _public_get("/git/ref/heads/main", deadline)
    if not isinstance(live_ref, dict) or live_ref.get("ref") != MAIN_REF:
        return "hosted"
    obj = live_ref.get("object")
    if not isinstance(obj, dict) or obj.get("type") != "commit" or obj.get("sha") != source:
        return "hosted"
    subprocess.run(["git", "fetch", "--no-tags", "origin", MAIN_REF], cwd=ROOT,
                   text=True, capture_output=True, timeout=_request_timeout(deadline), check=True)
    live = subprocess.run(["git", "rev-parse", "FETCH_HEAD"], cwd=ROOT, text=True,
                          capture_output=True, timeout=_request_timeout(deadline), check=True).stdout.strip()
    if live != source:
        return "hosted"
    fresh = _latest_individual_status(source, deadline)
    if fresh is None or not _scott(fresh.get("creator")) or not _same_status(candidate, fresh):
        return "hosted"
    return "private"


def private_route(source, before):
    if not isinstance(source, str) or not SHA.fullmatch(source) or not SHA.fullmatch(REVIEWED_CONTROL_PIN):
        return "hosted"
    if not isinstance(before, str) or not SHA.fullmatch(before) or before == source:
        return "hosted"
    try:
        recipe = (ROOT / ".github/workflows/bash-launch.yml").read_bytes()
    except OSError:
        return "hosted"
    if hashlib.sha256(recipe).hexdigest() != REVIEWED_BASH_RECIPE:
        return "hosted"
    deadline = time.monotonic() + ROUTE_BUDGET
    absence_deadline = time.monotonic() + INITIAL_ABSENCE_GRACE
    pending = None
    while True:
        try:
            route = _private_evidence(source, before, deadline)
            if isinstance(route, dict):  # Recognized pending; never credit it as success.
                age = time.time() - _instant(route["created_at"]).timestamp()
                if route != pending and age > INITIAL_ABSENCE_GRACE:
                    return "hosted"
                pending, route = route, "pending"
            elif route == "absent" and pending is not None:
                return "hosted"
        except (KeyError, TypeError, ValueError, OSError, subprocess.SubprocessError):
            return "hosted"
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return "hosted"
        if route == "absent" and time.monotonic() >= absence_deadline:
            return "hosted"
        if route not in {"pending", "absent"}:
            return route
        if remaining <= POLL_SECONDS:
            return "hosted"
        time.sleep(min(POLL_SECONDS, max(0.0, absence_deadline-time.monotonic())) if route == "absent" else POLL_SECONDS)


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
    # A queued Bash workflow must not keep using a superseded controller pin.
    routing_paths = ("scripts/apple_ci_main.py", BASH_CONTROL_PIN_PATH) if suite == "bash-launch" else ()
    return bool(git(
        "diff", "--name-only", "--no-renames", trigger, source, "--",
        *(f".github/workflows/{path}" for path in recipe_paths), *routing_paths,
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


def gh(*args, timeout=90):
    return subprocess.run(["gh", *args], text=True, stdout=subprocess.PIPE, timeout=timeout, check=True).stdout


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
    if result == "private" and (attempt != 1 or source_attempt != 1 or source != trigger):
        raise SystemExit("Private Bash credit requires the first attempt on its exact trigger.")
    if result == "private":
        detail = f"Accepted private Bash launch success from `{private_context()}`; hosted Bash did not run."
    elif result == "success":
        detail = "GitHub reports a successful suite result."
    else:
        jobs = api_rows(f"repos/{repo}/actions/runs/{run_id}/attempts/{attempt}/jobs?per_page=100", "jobs") if source else []
        detail = describe(suite, source, jobs)
    body = f"{identity}: {attempt_url}\n\n{detail}"
    if suite == "bash-launch" and attempt > 1 and source and result == "incomplete":
        remedy = "Bash validation incomplete. Re-run all jobs or dispatch Bash launch on main."
        summary(f"{body}\n\n{remedy}")
        if source_attempt != attempt:
            raise SystemExit(remedy)
    if source_attempt != attempt:
        provenance = (
            f"Source selection ran in [attempt {source_attempt}]({run_url}/attempts/{source_attempt}), not this attempt."
            if source_attempt is not None else "Source selection did not record an attempt."
        )
        summary(f"{body}\n\n{provenance} The main failure issue was not changed.")
        return

    if result == "private":
        summary(body)
    title = TITLES[suite]
    issues = api_rows(f"repos/{repo}/issues?state=open&per_page=100")
    number = next((row["number"] for row in issues if row["title"] == title and "pull_request" not in row), None)
    if result in {"success", "private"}:
        if number is not None and source and still_current(suite, source, trigger):
            comment = body if result == "private" else f"{identity}: {attempt_url}"
            gh("issue", "close", str(number), "--repo", repo, "--comment", f"Green again. {comment}")
        return
    if number is None:
        gh("issue", "create", "--repo", repo, "--title", title, "--body", body)
    else:
        gh("issue", "comment", str(number), "--repo", repo, "--body", body)


def cli(args):
    match args:
        case ["select", before, after]:
            print("suites=" + json.dumps(select(before, after)))
        case ["route-private", suite, source, before] if suite == "bash-launch" and SHA.fullmatch(source):
            print("route=" + private_route(source, before))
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
            suite in TITLES and (not source or SHA.fullmatch(source)) and (
                result in {"success", "incomplete"} or (
                    result == "private" and suite == "bash-launch" and source and SHA.fullmatch(REVIEWED_CONTROL_PIN)
                )
            )
        ):
            report(suite, source, int(source_attempt) if source_attempt else None, result)
        case _:
            raise SystemExit(
                "usage: apple_ci_main.py select BEFORE AFTER | select-suite SUITE | resolve-source SUITE"
                " | route-private bash-launch SOURCE BEFORE | report SUITE SOURCE SOURCE_ATTEMPT RESULT"
            )


if __name__ == "__main__":
    cli(sys.argv[1:])
