"""Select a Linux CI plan for a pull request targeting main."""

from __future__ import annotations

import argparse
import os
import subprocess
import sys
from enum import StrEnum
from pathlib import Path

if __package__:
    from .release_bump_diff import exact_changes, git, touches_server_version, version_pair
    from .release_version import ReleaseVersion, validate_new_version, version_key
else:
    from release_bump_diff import exact_changes, git, touches_server_version, version_pair
    from release_version import ReleaseVersion, validate_new_version, version_key


class Plan(StrEnum):
    FULL = "full"
    PATHS = "paths"
    VERSION_ONLY = "version-only"


def _release_tags(cwd: Path) -> list[str]:
    return git(cwd, "tag", "--list", "v*").decode("utf-8", errors="surrogateescape").split("\n")


def select(cwd: Path, base: str, merge: str) -> tuple[Plan, str]:
    if git(cwd, "rev-parse", "--verify", "HEAD").strip().decode("ascii") != merge:
        raise ValueError("checkout HEAD is not the tested PR merge commit")

    try:
        if git(cwd, "rev-parse", "--verify", "refs/remotes/origin/main").strip().decode("ascii") != base:
            return Plan.FULL, "The fetched main and PR event base differ; running all Linux lanes."
        parents = git(cwd, "show", "-s", "--format=%P", merge).decode("ascii").split()
        if len(parents) != 2 or parents[0] != base:
            return Plan.FULL, "The tested checkout is not a merge of the event base and PR; running all Linux lanes."
        if git(cwd, "status", "--porcelain=v1", "--untracked-files=normal"):
            return Plan.FULL, "The tested checkout is not clean; running all Linux lanes."
        changes = exact_changes(cwd, base, merge)
        pair = version_pair(cwd, changes)
        if pair is None:
            if touches_server_version(cwd, changes):
                return Plan.FULL, "The server version comparison is invalid or includes other changes; running all Linux lanes."
            return Plan.PATHS, "The tested PR does not change the server version; using normal Linux path selection."
    except (OSError, subprocess.SubprocessError, ValueError):
        return Plan.FULL, "The exact tested PR comparison is unavailable; running all Linux lanes."

    try:
        old, new = map(ReleaseVersion.parse, pair)
        if version_key(new) <= version_key(old):
            raise ValueError("the new version must be newer than the base package version")
        validate_new_version(new, _release_tags(cwd))
    except (OSError, subprocess.SubprocessError, ValueError) as error:
        # Full coverage, even if tag enumeration (rather than version validation) failed.
        return Plan.FULL, f"The release version could not be qualified ({error}); running all Linux lanes."

    return Plan.VERSION_ONLY, (
        f"`{base}` → `{merge}` changes only `phoenix_ide` from `{old}` to `{new}` "
        "in the package manifest and matching Cargo.lock entry. Early source checks and task "
        "validation run here; the full Linux suites run on the exact merged source."
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base")
    parser.add_argument("merge")
    args = parser.parse_args()
    plan, reason = select(Path.cwd(), args.base, args.merge)
    print(reason, file=sys.stderr)
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with Path(summary).open("a", encoding="utf-8") as out:
            print(reason, file=out)
    print(plan)


if __name__ == "__main__":
    main()
