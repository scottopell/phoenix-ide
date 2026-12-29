#!/usr/bin/env python3
"""Maintain optional Apple CI advice using trusted code and a PR's live state."""

import json
import os
import re
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path


MARKER = "<!-- phoenix-apple-ci-advice -->"
BOT_ID = 41898282  # github-actions[bot] on github.com
RECOMMENDATIONS = {
    "ci:app": ("macos-app", "macOS app"),
    "ci:launchd": ("native-launchd", "native launchd"),
    "ci:bash": ("bash-launch", "Bash launch"),
    "ci:helper": ("helper", "Mac helper qualification"),
    "ci:ios": ("ios", "iOS simulator"),
}
SUITES = frozenset(suite for suite, _ in RECOMMENDATIONS.values())
MANAGED_LABELS = frozenset(RECOMMENDATIONS) | {"ci:macos"}
RETRIES = 3


class AdviceError(Exception):
    pass


def is_oid(value):
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{40}", value) is not None


def is_id(value):
    return type(value) is int and value > 0


@dataclass(frozen=True)
class Snapshot:
    base: str
    head: str
    open: bool
    labels: frozenset[str]


def targets_main(pr, repository):
    base = pr["base"]
    return base["ref"] == "main" and base["repo"]["full_name"] == repository


class GitHub:
    def __init__(self, repository, number, token):
        self.repository = repository
        self.number = number
        self.root = f"repos/{repository}"
        self.comment_list = f"{self.root}/issues/{number}/comments"
        self.env = {**os.environ, "GH_TOKEN": token}

    def _api(self, method, path, *, body=None, paginate=False):
        args = ["gh", "api", "--hostname", "github.com", "--method", method, path]
        if paginate:
            args += ["--paginate", "--slurp"]
        payload = None
        if body is not None:
            args += ["--input", "-"]
            payload = json.dumps({"body": body})
        try:
            response = subprocess.run(
                args, input=payload, capture_output=True, text=True,
                check=True, timeout=30, env=self.env,
            )
            return json.loads(response.stdout) if method == "GET" else None
        except (OSError, subprocess.SubprocessError, ValueError) as error:
            raise AdviceError(f"GitHub API request failed: {method} {path}") from error

    def snapshot(self):
        pr = self._api("GET", f"{self.root}/pulls/{self.number}")
        try:
            if pr["number"] != self.number:
                raise ValueError
            if not targets_main(pr, self.repository):
                return None
            base, head = pr["base"]["sha"], pr["head"]["sha"]
            state, labels = pr["state"], pr["labels"]
            if not is_oid(base) or not is_oid(head) or state not in ("open", "closed"):
                raise ValueError
            if not isinstance(labels, list) or not all(isinstance(label["name"], str) for label in labels):
                raise ValueError
            managed = MANAGED_LABELS.intersection(label["name"] for label in labels)
            return Snapshot(base, head, state == "open", managed)
        except (KeyError, TypeError, ValueError) as error:
            raise AdviceError("Invalid current pull request state from GitHub") from error

    def owned_comments(self):
        pages = self._api("GET", f"{self.comment_list}?per_page=100", paginate=True)
        if not isinstance(pages, list) or not pages or any(not isinstance(page, list) for page in pages):
            raise AdviceError("Invalid GitHub comment pages")
        owned = {}
        for page in pages:
            for comment in page:
                if not isinstance(comment, dict):
                    raise AdviceError("Invalid GitHub comment")
                user, body = comment.get("user"), comment.get("body")
                if not (isinstance(user, dict) and user.get("id") == BOT_ID
                        and user.get("login") == "github-actions[bot]" and user.get("type") == "Bot"):
                    continue
                if not isinstance(body, str) or not (body == MARKER or body.startswith(MARKER + "\n")):
                    continue
                if not is_id(comment.get("id")):
                    raise AdviceError("Invalid Apple advice comment ID")
                owned[comment["id"]] = body
        return sorted(owned.items())

    def create(self, body):
        self._api("POST", self.comment_list, body=body)

    def update(self, comment_id, body):
        self._api("PATCH", f"{self.root}/issues/comments/{comment_id}", body=body)

    def delete(self, comment_id):
        self._api("DELETE", f"{self.root}/issues/comments/{comment_id}")


def git(cwd, *args):
    return subprocess.run(
        ["git", "--no-replace-objects", "-c", "core.hooksPath=/dev/null", *args], cwd=cwd,
        capture_output=True, text=True, check=True, timeout=45,
        env={**os.environ, "GIT_TERMINAL_PROMPT": "0"},
    ).stdout.strip()


def git_merge_base(cwd, remote, number, snapshot):
    fetch = (
        "fetch", "--no-tags", "--no-recurse-submodules", "--no-auto-maintenance",
        "--no-write-fetch-head", "--refmap=", "--", remote,
    )
    try:
        git(cwd, *fetch, snapshot.base, snapshot.head)
    except subprocess.CalledProcessError:
        # Fork objects may only be fetchable via the base repository's PR ref.
        git(cwd, *fetch, "refs/heads/main", f"refs/pull/{number}/head")
    if git(cwd, "rev-parse", "--is-shallow-repository") != "false":
        raise AdviceError("Apple advice cannot use shallow Git history")
    bases = git(cwd, "merge-base", "--all", snapshot.base, snapshot.head).splitlines()
    if len(bases) != 1 or not is_oid(bases[0]):
        raise AdviceError("Apple advice could not identify a unique merge base")
    return bases[0]


def advice_body(snapshot, *, classify, cwd, remote, number):
    covered = {suite for label, (suite, _) in RECOMMENDATIONS.items() if label in snapshot.labels}
    if "ci:macos" in snapshot.labels:
        covered.update(SUITES - {"ios"})
    if not snapshot.open or SUITES <= covered:
        return None
    try:
        base = git_merge_base(cwd, remote, number, snapshot)
        impact = classify(base, snapshot.head, cwd=cwd)
        suites = frozenset(impact.suites)
        complete = impact.complete is True and suites <= SUITES
        premerge = impact.premerge_suites if complete else SUITES
    except (AdviceError, OSError, subprocess.SubprocessError, ValueError):
        suites, premerge, complete = frozenset(), SUITES, False

    main_coverage, options = [], []
    if complete and suites <= covered:
        return None
    for label, (suite, description) in RECOMMENDATIONS.items():
        if complete and suite in suites:
            main_coverage.append(description)
        if suite in premerge and suite not in covered:
            options.append(f"- `{label}` runs the full suite: {description}.")
    if not main_coverage and not options:
        return None
    body = [MARKER]
    if complete:
        body.append(f"**Routine Apple coverage on main:** {', '.join(main_coverage)}.")
        if not options:
            body.append("This is build or version coverage, not a reason to request the full pre-merge suite.")
    else:
        body.append("Apple CI impact could not be determined completely.")
    if options:
        body.extend(["", "**Optional before merge:** Add a label only if you need Apple results on this PR. "
                     "No label is required; main runs the affected checks after merge.", *options])
    body.extend(["", f"This advice applies to head `{snapshot.head}` against `main` at `{snapshot.base}`. "
                 "It does not start CI."])
    return "\n".join(body)


def apply_comment(github, owned, body):
    if body is None:
        for comment_id, _ in owned:
            github.delete(comment_id)
        return bool(owned)
    if not owned:
        github.create(body)
        return True
    (keep, existing), *duplicates = owned
    if existing != body:
        github.update(keep, body)
    for comment_id, _ in duplicates:
        github.delete(comment_id)
    return existing != body or bool(duplicates)


def reconcile(github, *, classify, cwd, remote):
    # Events only wake this job; neither their head nor their label list is authoritative.
    for _ in range(RETRIES):
        snapshot = github.snapshot()
        if snapshot is None:
            return
        body = advice_body(snapshot, classify=classify, cwd=cwd, remote=remote, number=github.number)
        owned = github.owned_comments()
        if github.snapshot() != snapshot:
            continue
        changed = apply_comment(github, owned, body)
        # The comment API has no conditional writes keyed to PR state.
        if not changed or github.snapshot() == snapshot:
            return
    raise AdviceError("Pull request changed while publishing Apple CI advice; giving up on this run")


def main():
    if os.environ["GITHUB_EVENT_NAME"] != "pull_request_target":
        return
    repository = os.environ["GITHUB_REPOSITORY"]
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9-]*/[A-Za-z0-9_.-]+", repository):
        raise AdviceError("Invalid base repository name")
    event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text(encoding="utf-8"))
    number = event["number"]
    if not is_id(number) or not targets_main(event["pull_request"], repository):
        return
    from apple_ci_impact import compare

    github = GitHub(repository, number, os.environ.pop("GH_TOKEN"))
    # PR objects go in a disposable bare repository, never in the trusted checkout.
    with tempfile.TemporaryDirectory(prefix="apple-ci-advice-") as cwd:
        git(cwd, "init", "--bare", "--template=")
        reconcile(github, classify=compare, cwd=cwd, remote=f"https://github.com/{repository}.git")


if __name__ == "__main__":
    try:
        main()
    except AdviceError as error:
        sys.exit(str(error))
