#!/usr/bin/env python3
"""Select Apple CI suites from two exact commit trees, without a checkout.

The caller chooses the comparison endpoints (e.g. a PR merge base or the
last tested main commit). This is not an ancestry or release-admission check.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import tomllib
from collections import defaultdict
from collections.abc import Iterator, Mapping
from dataclasses import dataclass
from pathlib import Path
from types import MappingProxyType

ROOT = Path(__file__).resolve().parents[1]
SUITES = ("macos-app", "native-launchd", "bash-launch", "helper", "ios")
ALL_SUITES = frozenset(SUITES)
RUST_SERVER = ("native-launchd", "bash-launch")
CARGO = (*RUST_SERVER, "ios")
MANIFEST = "crates/phoenix-ide/Cargo.toml"
LOCKFILE = "Cargo.lock"
_SERVER_BUILD = "native server build inputs"
_PACKAGE_VERSION = "desktop package version"


@dataclass(frozen=True)
class Impact:
    suites: frozenset[str]
    complete: bool
    version_only: bool
    reasons: Mapping[str, tuple[str, ...]]

    @property
    def premerge_suites(self) -> frozenset[str]:
        """Point out specific risks without recommending a full suite for a generic rebuild."""
        return frozenset(suite for suite, areas in self.reasons.items()
                         if set(areas) - {_SERVER_BUILD, _PACKAGE_VERSION})


def _impact(reasons: Mapping[str, tuple[str, ...]], *, complete=True, version_only=False) -> Impact:
    return Impact(frozenset(reasons), complete, version_only, MappingProxyType(dict(reasons)))


# Each row is (reason, suites, paths); a trailing slash matches a directory.
# Rules accumulate: the desktop job also runs Python deployment tests, but the
# native job's --restart-only harness does not run the Python activation helper.
_RULES = (
    ("macOS Swift app and packaging", ("macos-app",), ("macos/Phoenix/",)),
    ("iOS app or Markdown library", ("ios",), (
        "ios/", "crates/phoenix-markdown/", "crates/phoenix-markdown-ffi/",
        "scripts/build-ios-markdown.sh", "scripts/ios_capture_skips.sh",
        "scripts/ios_release.py", "ui/src/fixtures/assistantFinalization/acl-reply.md",
    )),
    ("Apple CI selection or reporting", SUITES, (
        "scripts/apple_ci_impact.py", "scripts/apple_ci_main.py", "tests/devpy/test_apple_ci_impact.py",
        ".github/workflows/apple-main.yml", ".github/workflows/apple-main-suite.yml", ".github/workflows/apple-pr.yml",
        ".github/workflows/main-failure-issue.yml", ".gitattributes",
    )),
    ("macOS app workflow", ("macos-app", "native-launchd"), (".github/workflows/macos-app.yml",)),
    ("Bash launch or process identity", ("bash-launch",), (
        ".github/workflows/bash-launch.yml", "crates/phoenix-core/src/process_identity.rs",
        "crates/phoenix-core/src/platform.rs", "crates/phoenix-tools/src/bash.rs",
        "crates/phoenix-tools/src/bash/", "crates/phoenix-ide/src/runtime/close_retirement.rs",
        "crates/phoenix-ide/src/runtime/close_retirement/",
    )),
    ("iOS workflows", ("ios",), (".github/workflows/ios.yml", ".github/workflows/ios-testflight.yml")),
    ("helper qualification workflow", ("helper",), (
        ".github/workflows/ci.yml", ".github/workflows/release-helper.yml",
    )),
    ("desktop release and packaging checks", ("macos-app",), (
        ".github/workflows/release.yml", "scripts/check-signed-helper.cjs",
        "scripts/incident_stapler_controller.py", "scripts/publish-release-assets.sh",
        "scripts/release_version.py", "scripts/sign-notarize-browser-cli.sh",
        "scripts/tag-release.sh", "scripts/test-check-signed-helper.cjs",
        "scripts/test-desktop-release-workflow.py", "scripts/test-publish-release-assets.sh",
        "scripts/test-verify-published-release.sh", "scripts/test_release_version.py",
        "scripts/verify-published-release.sh", "specs/desktop-release/desktop-release.allium",
        "docs/releases/v0.13.0-rc.2.md",
    )),
    ("Python deployment helper", ("macos-app", "helper"), (
        "dev.py", "scripts/launchd_deploy_helper.py", "tests/devpy/test_simple_launchd_helper.py",
        "tests/integration/qualify_release_helper.py",
    )),
    ("macOS deployment tests", ("macos-app",), (
        "scripts/systemd_deploy_helper.py", "tests/devpy/test_launchd_deploy.py",
        "tests/devpy/test_launchd_deploy_harness.py", "tests/devpy/test_launchd_restart.py",
    )),
    ("launchd restart harness", ("macos-app", "native-launchd"), (
        "tests/integration/launchd_deploy_harness.py",
    )),
    ("server contract used by the macOS app", ("macos-app",), (
        MANIFEST, "crates/phoenix-ide/build.rs", "crates/phoenix-ide/src/main.rs",
        "crates/phoenix-ide/src/lib.rs", "crates/phoenix-ide/src/tls.rs",
        "crates/phoenix-ide/src/logging.rs", "crates/phoenix-ide/src/api/deployment.rs",
        "crates/phoenix-ide/src/api/installation_ownership.rs", "crates/phoenix-launchd/",
        "crates/phoenix-core/src/runtime_env.rs", "crates/phoenix-tools/src/bash/reaper.rs",
        "ui/src/generated/DeploymentInfo.ts",
    )),
    ("workspace manifest or lockfile", ("macos-app", *CARGO), ("Cargo.toml", LOCKFILE)),
    ("Rust toolchain or Cargo configuration", CARGO, ("rust-toolchain.toml", ".cargo/")),
    ("native Clippy configuration", ("native-launchd",), ("clippy.toml",)),
    ("UI assets embedded in the native server", RUST_SERVER, ("ui/dist/",)),
    ("inputs compiled into Bash test targets", ("bash-launch",), (
        "ast-grep-rules/rust-list-writes-through-list-write.yml", "specs/blocking-waits/executive.md",
        "scripts/qa/ember-event-eval/cases.json", "scripts/qa/ember-event-eval/expected.json",
    )),
)

# Both native Rust jobs build phoenix_ide. Keep the server's whole local
# dependency graph in scope, even when the edited module isn't the launcher.
_SERVER_CRATES = frozenset((
    "phoenix-agents", "phoenix-bash-display", "phoenix-browser", "phoenix-core",
    "phoenix-db", "phoenix-ide", "phoenix-launchd", "phoenix-llm", "phoenix-mcp",
    "phoenix-skills", "phoenix-state-machine", "phoenix-svg", "phoenix-terminal",
    "phoenix-time", "phoenix-tls", "phoenix-tools", "phoenix-workflow",
))

# These areas aren't built by the Apple jobs unless named above. Unclassified
# paths outside these areas select all suites rather than silently skip one.
_IRRELEVANT = (
    ".agents/", "ast-grep-rules/", "docs/", "fixtures/", "patches/kache/", "scripts/qa/",
    "skills/", "specs/", "static/", "tasks/", "tests/", "ui/", "crates/phoenix-drive-turn/",
    ".github/actions/setup-sccache/", ".github/workflows/apple-advice.yml",
    ".github/workflows/history-geometry-repro.yml",
    ".github/workflows/question-loading-qa.yml", ".github/workflows/settled-reading-qa.yml",
    ".github/workflows/sidebar-visual-qa.yml", ".github/workflows/tool-results-qa.yml",
    ".config/nextest.toml", ".gitignore", ".node-version", ".phoenix-ide.dev.env",
    "AGENTS.md", "BLOAT_REPORT.md", "CLAUDE.md", "CLOSE-ARCHITECTURE-REDUCTION.md",
    "CLOSE-MILESTONE-STATUS.md", "ISSUE_TRIAGE.md", "LAUNCHD.md", "README.md", "SPEARS.md",
    "SPEARS_AGENT.md", "TLS.md", "VISION.md", "deny.toml", "phoenix-client.py", "skills-lock.json",
    "scripts/apple_ci_advice.py", "scripts/replay_apple_ci.py",
)


def _matches(path: str, patterns: tuple[str, ...]) -> bool:
    return any(path.startswith(p) if p.endswith("/") else path == p for p in patterns)


def _path_reasons(path: str) -> Iterator[tuple[str, tuple[str, ...]]]:
    known = False
    for area, suites, paths in _RULES:
        if _matches(path, paths):
            known = True
            yield area, suites
    root, _, remainder = path.partition("/")
    crate, _, member_path = remainder.partition("/")
    if root == "crates":
        if member_path == "Cargo.toml":
            # Cargo loads all workspace member manifests, including for an iOS-only build.
            known = True
            yield "workspace member manifest", CARGO
        elif crate in _SERVER_CRATES:
            known = True
            yield _SERVER_BUILD, RUST_SERVER
    if not known and not _matches(path, _IRRELEVANT):
        yield "unclassified repository path", SUITES


_OBJECT_ID = re.compile(r"(?:[0-9a-f]{40}|[0-9a-f]{64})")
_EMPTY_TREES = {
    hashlib.new(algorithm, b"tree 0\0", usedforsecurity=False).hexdigest().encode("ascii")
    for algorithm in ("sha1", "sha256")
}


def _git(cwd: Path | str, *args: str) -> bytes:
    return subprocess.run(
        ["git", "--no-replace-objects", *args], cwd=cwd, check=True, capture_output=True,
        env={**os.environ, "GIT_NO_LAZY_FETCH": "1"}, timeout=30,
    ).stdout


@dataclass(frozen=True)
class _Change:
    path: str
    before_mode: bytes
    after_mode: bytes
    before_oid: bytes
    after_oid: bytes


def _changes(cwd: Path | str, base: str, head: str) -> list[_Change]:
    # No rename detection: old and new names are seen independently as D/A,
    # even for a low-similarity move or a diff with many rename candidates.
    raw = _git(
        cwd, "diff-tree", "-r", "-t", "-z", "--raw", "--no-commit-id", "--no-abbrev",
        "--no-relative", "--no-renames", "--no-ext-diff", "--no-textconv",
        "--ignore-submodules=none", base, head, "--",
    )
    *records, terminator = raw.split(b"\0")
    if terminator or len(records) % 2:
        raise ValueError("incomplete Git diff output")
    changes = []
    for header, name in zip(records[::2], records[1::2], strict=True):
        before, after, old, new, status = header.removeprefix(b":").split(b" ")
        if not header.startswith(b":") or not name or status not in (b"A", b"D", b"M", b"T"):
            raise ValueError("unrecognized Git diff record")
        # Git also emits ancestor trees with -t. Their leaves carry the changes;
        # only an explicit empty tree can change without a corresponding leaf.
        if {before, after} <= {b"040000", b"000000"} and not (
            old in _EMPTY_TREES or new in _EMPTY_TREES
        ):
            continue
        changes.append(_Change(os.fsdecode(name), before, after, old, new))
    return changes


_VERSION = rb'((?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)(?:-rc\.[1-9][0-9]*)?)'
_MANIFEST_VERSION = re.compile(rb'(?m)^version = "' + _VERSION + rb'"\r?$')
_LOCK_VERSION = re.compile(rb'(?m)^\[\[package\]\]\r?\nname = "phoenix_ide"\r?\nversion = "' + _VERSION + rb'"\r?$')


def _server_version(data: bytes, *, lockfile: bool) -> bytes | None:
    try:
        document = tomllib.loads(data.decode("utf-8"))
    except (ValueError, RecursionError):
        return None
    packages = document.get("package")
    if not lockfile:
        packages = [packages]
    if not isinstance(packages, list):
        return None
    own = [entry for entry in packages if isinstance(entry, dict) and entry.get("name") == "phoenix_ide"]
    if len(own) != 1 or "source" in own[0]:
        return None
    version = own[0].get("version")
    return version.encode("ascii") if isinstance(version, str) and version.isascii() else None


def _only_server_version(cwd: Path | str, changes: list[_Change]) -> bool:
    if len(changes) != 2 or {change.path for change in changes} != {MANIFEST, LOCKFILE}:
        return False
    versions = set()
    for change in changes:
        if change.before_mode != change.after_mode or change.before_mode not in (b"100644", b"100755"):
            return False
        before = _git(cwd, "cat-file", "blob", change.before_oid.decode("ascii"))
        after = _git(cwd, "cat-file", "blob", change.after_oid.decode("ascii"))
        lockfile = change.path == LOCKFILE
        pattern = _LOCK_VERSION if lockfile else _MANIFEST_VERSION
        old = _server_version(before, lockfile=lockfile)
        new = _server_version(after, lockfile=lockfile)
        if old is None or new is None or old == new:
            return False
        matches = [match for match in pattern.finditer(before) if match[1] == old]
        if len(matches) != 1 or not re.fullmatch(_VERSION, new):
            return False
        start, end = matches[0].span(1)
        if after != before[:start] + new + before[end:]:
            return False
        versions.add((old, new))
    return len(versions) == 1


def compare(base: str, head: str, *, cwd: Path | str = ROOT) -> Impact:
    """Compare available full commit hashes; unprovable diffs select everything."""
    try:
        for commit in (base, head):
            if not _OBJECT_ID.fullmatch(commit) or _git(
                cwd, "rev-parse", "--verify", "--end-of-options", f"{commit}^{{commit}}",
            ).strip() != commit.encode("ascii"):
                raise ValueError("expected an exact commit object ID")
        changes = _changes(cwd, base, head)
        if _only_server_version(cwd, changes):
            # The desktop packaging smoke test consumes the version itself.
            return _impact({"macos-app": (_PACKAGE_VERSION,)}, version_only=True)
    except (OSError, subprocess.SubprocessError, ValueError):
        return _impact({suite: ("commit comparison unavailable",) for suite in SUITES}, complete=False)

    reasons: dict[str, set[str]] = defaultdict(set)
    for change in changes:
        for area, suites in _path_reasons(change.path):
            for suite in suites:
                reasons[suite].add(area)
    return _impact({suite: tuple(sorted(areas)) for suite, areas in reasons.items()})


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", help="full base commit ID")
    parser.add_argument("head", help="full head commit ID")
    parser.add_argument("--cwd", type=Path, default=ROOT, help="Git repository to compare")
    parser.add_argument("--github-output", action="store_true", help="print GitHub Actions booleans")
    args = parser.parse_args()
    impact = compare(args.base, args.head, cwd=args.cwd)
    if args.github_output:
        for key, value in {
            **{suite.replace("-", "_"): suite in impact.suites for suite in SUITES},
            "version_only": impact.version_only,
            "complete": impact.complete,
        }.items():
            print(f"{key}={str(value).lower()}")
    else:
        print(json.dumps({
            "suites": sorted(impact.suites), "complete": impact.complete,
            "version_only": impact.version_only, "reasons": dict(impact.reasons),
        }, sort_keys=True))


if __name__ == "__main__":
    main()
