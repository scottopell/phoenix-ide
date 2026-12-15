#!/usr/bin/env python3
"""Reproduce the frozen Apple CI sample in docs/apple-ci-replay.md (Git only)."""

import re
import subprocess
from collections import Counter
from pathlib import Path

from apple_ci_impact import compare

ROOT = Path(__file__).resolve().parents[1]
BASELINE = "b30edeb6f981090d0aadd0cfb11b729287b1a181"
SAMPLE_SIZE = 21
CONTROLS = ("63888553a2a399ed24e37bf15e220cfd1bb3621f", "7c5814bec6a2060258fe9d2b365f4c6d19778563")
MAC_SUITES = frozenset({"macos-app", "native-launchd", "bash-launch", "helper"})


def git(*args: str) -> str:
    return subprocess.check_output(["git", *args], cwd=ROOT, text=True)


def before_rules() -> dict[str, dict[str, list[str]]]:
    rules: dict[str, dict[str, list[str]]] = {"pull_request": {}, "push": {}}
    for suite in ("macos-app", "bash-launch", "ios"):
        workflow = git("show", f"{BASELINE}:.github/workflows/{suite}.yml")
        for event, by_suite in rules.items():
            paths = re.search(
                rf"^  {event}:\n(?:    [^\n]+\n)*?    paths:\n((?:      - [^\n]+\n)+)",
                workflow,
                re.MULTILINE,
            )
            if not paths:
                raise ValueError(f"Expected pinned {event} path list in {suite}.yml")
            by_suite[suite] = [line.removeprefix("      - ").strip("\"'") for line in paths[1].splitlines()]
    ci = git("show", f"{BASELINE}:.github/workflows/ci.yml")
    helper = re.search(
        r'if git diff --quiet "origin/\$BASE_REF\.\.\.HEAD" -- \\\n(.*?)^          then ',
        ci,
        re.MULTILINE | re.DOTALL,
    )
    if not helper:
        raise ValueError("Expected pinned helper path list in ci.yml")
    rules["pull_request"]["helper"] = [line.strip().rstrip("\\").strip() for line in helper[1].splitlines()]
    return rules


def old_selection(paths: set[str], rules: dict[str, list[str]], *, push: bool) -> set[str]:
    suites = {"helper"} if push else set()
    for suite, patterns in rules.items():
        for pattern in patterns:
            if re.search(r"[+?*\[\]!]", pattern.removesuffix("/**")):
                raise ValueError(f"Unexpected glob in pinned workflow: {pattern}")
            if pattern.endswith("/**"):
                matched = any(path.startswith(pattern[:-2]) for path in paths)
            else:
                matched = pattern in paths
            if matched:
                suites.add(suite)
    if "macos-app" in suites:
        suites.add("native-launchd")
    return suites


def jobs(suites: set[str] | frozenset[str]) -> int:
    return len(suites) + ("ios" in suites)


def main() -> None:
    rules = before_rules()
    sample = git("rev-list", "--first-parent", f"--max-count={SAMPLE_SIZE}", BASELINE).splitlines()
    if len(sample) != SAMPLE_SIZE:
        raise ValueError("Checkout does not contain the full pinned sample")
    totals: Counter[str] = Counter()
    print("PR squash old-PR old-push impact broad-opt-in targeted-opt-in")
    for head in [*sample, *CONTROLS]:
        subject = git("show", "-s", "--format=%s", head).strip()
        pr = re.search(r"\(#(\d+)\)$", subject)
        if not pr:
            raise ValueError(f"Expected a squash PR at {head}")
        base = git("rev-parse", f"{head}^1").strip()
        paths = set(git("diff", "--name-only", "--no-renames", "-z", base, head, "--").split("\0")) - {""}
        old_pr = old_selection(paths, rules["pull_request"], push=False)
        old_push = old_selection(paths, rules["push"], push=True)
        result = compare(base, head, cwd=ROOT)
        if not result.complete:
            raise ValueError(f"Incomplete classifier comparison for {head}")
        mac = bool(result.suites & MAC_SUITES)
        ios = "ios" in result.suites
        opt_in = 4 * mac + 2 * ios
        targeted_mac = bool(result.premerge_suites & MAC_SUITES)
        targeted_ios = "ios" in result.premerge_suites
        targeted = 4 * targeted_mac + 2 * targeted_ios
        suites = ",".join(sorted(result.suites)) or "-"
        control = " (control)" if head in CONTROLS else ""
        print(f"#{pr[1]} {head[:9]} {jobs(old_pr)} {jobs(old_push)} {suites} {opt_in} {targeted}{control}")
        if not control:
            totals.update(
                old_pr=jobs(old_pr), old_push=jobs(old_push), impact=jobs(result.suites),
                opt_in=opt_in, mac_labels=mac, ios_labels=ios, labeled_prs=mac or ios,
                targeted=targeted, targeted_mac=targeted_mac, targeted_ios=targeted_ios,
                targeted_prs=targeted_mac or targeted_ios,
            )
    print(f"{len(sample)} PRs/pushes; zero-default PR jobs=0; {dict(totals)}")


if __name__ == "__main__":
    main()
