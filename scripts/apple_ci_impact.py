#!/usr/bin/env python3
"""Select Apple CI suites from two exact commit trees, without a checkout.

The caller chooses the comparison endpoints (e.g. a PR merge base or the
last tested main commit). This is not an ancestry or release-admission check.
"""

from __future__ import annotations

import argparse
import json
import subprocess
from collections import defaultdict
from collections.abc import Iterator, Mapping
from dataclasses import dataclass
from pathlib import Path
from types import MappingProxyType

if __package__:
    from .release_bump_diff import LOCKFILE, MANIFEST, exact_changes, version_pair
else:
    from release_bump_diff import LOCKFILE, MANIFEST, exact_changes, version_pair

ROOT = Path(__file__).resolve().parents[1]
BASH_CONTROL_PIN_PATH = "scripts/apple_ci_bash_control_pin.txt"
SUITES = ("macos-app", "native-launchd", "bash-launch", "helper", "ios")
ALL_SUITES = frozenset(SUITES)
RUST_SERVER = ("native-launchd", "bash-launch")
CARGO = (*RUST_SERVER, "ios")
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
    ("macOS Swift app and packaging", ("macos-app",), ("macos/Phoenix/", "crates/phoenix-ide/src/api/dictation/mlx.py")),
    ("iOS app or Markdown library", ("ios",), (
        "ios/", "crates/phoenix-markdown/", "crates/phoenix-markdown-ffi/",
        "scripts/build-ios-markdown.sh", "scripts/ios_capture_skips.sh",
        "scripts/ios_release.py", "ui/src/fixtures/assistantFinalization/acl-reply.md",
    )),
    ("Apple CI selection or reporting", SUITES, (
        "scripts/apple_ci_impact.py", "scripts/apple_ci_main.py", "scripts/release_bump_diff.py",
        "tests/devpy/test_apple_ci_impact.py",
        ".github/workflows/apple-main.yml", ".github/workflows/apple-main-suite.yml", ".github/workflows/apple-pr.yml",
        ".github/workflows/main-failure-issue.yml", ".gitattributes",
    )),
    ("macOS app workflow", ("macos-app", "native-launchd"), (".github/workflows/macos-app.yml",)),
    ("reviewed private Bash controller pin", ("bash-launch",), (BASH_CONTROL_PIN_PATH,)),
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
    ("native restart crate", ("native-launchd",), ("crates/phoenix-launchd/",)),
    ("Gmail Desktop native file protection", ("native-launchd",), (
        "crates/phoenix-mcp/src/gmail_desktop.rs", "crates/phoenix-mcp/src/gmail_desktop/",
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


def compare(base: str, head: str, *, cwd: Path | str = ROOT) -> Impact:
    """Compare available full commit hashes; unprovable diffs select everything."""
    try:
        changes = exact_changes(cwd, base, head)
        if version_pair(cwd, changes) is not None:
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
