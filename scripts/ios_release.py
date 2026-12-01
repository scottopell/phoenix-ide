#!/usr/bin/env python3
"""Archive, check and ship the iOS app to TestFlight. Used by CI and by hand; see ios/README.md.

  ios_release.py gate SHA              the commit is the head of main and its iOS CI passed
  ios_release.py head SHA              the commit is still the head of main
  ios_release.py archive ARCHIVE       build an unsigned Release archive and check it
  ios_release.py validate ARCHIVE      sign and export it, check the result, upload nothing
  ios_release.py upload ARCHIVE        validate, then upload to TestFlight

Signing needs APPLE_TEAM_ID. With APP_STORE_CONNECT_KEY_ID, APP_STORE_CONNECT_ISSUER_ID and
APP_STORE_CONNECT_API_KEY it signs with that key; with none of the three, as the Xcode account.
"""

import argparse
import datetime
import json
import os
import plistlib
import re
import subprocess
import sys
import tempfile
import urllib.parse
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PROJECT = ROOT / "ios/PhoenixMobile"
REPOSITORY = "scottopell/phoenix-ide"
WORKFLOW = ".github/workflows/ios.yml"
BUNDLE_ID = "com.scottopell.phoenix-ide"
MINIMUM_SDK = 26
KEY_VARIABLES = ("APP_STORE_CONNECT_KEY_ID", "APP_STORE_CONNECT_ISSUER_ID", "APP_STORE_CONNECT_API_KEY")

# developer.apple.com/documentation/bundleresources/describing-use-of-required-reason-api
REQUIRED_REASON_SYMBOLS = {
    "NSPrivacyAccessedAPICategoryUserDefaults": {"_OBJC_CLASS_$_NSUserDefaults"},
    "NSPrivacyAccessedAPICategorySystemBootTime": {"_mach_absolute_time"},
    # Apple lists the getattrlist calls under both disk space and file timestamps.
    "NSPrivacyAccessedAPICategoryDiskSpace": {
        "_statfs", "_statvfs", "_fstatfs", "_fstatvfs",
        "_getattrlist", "_fgetattrlist", "_getattrlistat",
        "_NSURLVolumeAvailableCapacityKey", "_NSURLVolumeAvailableCapacityForImportantUsageKey",
        "_NSURLVolumeAvailableCapacityForOpportunisticUsageKey", "_NSURLVolumeTotalCapacityKey",
        "_NSFileSystemFreeSize", "_NSFileSystemSize",
    },
    "NSPrivacyAccessedAPICategoryFileTimestamp": {
        "_stat", "_fstat", "_fstatat", "_lstat", "_getattrlist", "_fgetattrlist",
        "_getattrlistat", "_getattrlistbulk",
        "_NSFileCreationDate", "_NSFileModificationDate",
        "_NSURLContentModificationDateKey", "_NSURLCreationDateKey",
    },
}
REQUIRED_REASON_SELECTORS = {
    "NSPrivacyAccessedAPICategorySystemBootTime": {"systemUptime"},
    "NSPrivacyAccessedAPICategoryActiveKeyboards": {"activeInputModes"},
    "NSPrivacyAccessedAPICategoryFileTimestamp": {"fileModificationDate"},
}
# Present in every Debug build: the fixture harness and the UI-test reset.
DEBUG_MARKERS = (b"FixtureAppLaunch", b"FixtureScenario", b"-ui-testing-reset")


class ReleaseError(Exception):
    pass


def run(command, **options):
    try:
        return subprocess.run(command, check=True, **options)
    except (subprocess.CalledProcessError, OSError) as error:
        raise ReleaseError(f"{command[0]} {command[1]} failed: {error}") from error


# --- gate -------------------------------------------------------------------------------------


def ci_paths(workflow_text):
    """The push path filter of ios.yml: what iOS CI is run for, so what its result covers."""
    paths = []
    in_push = in_paths = False
    for line in workflow_text.splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        indent = len(line) - len(line.lstrip())
        if indent <= 2:
            in_push, in_paths = line == "  push:", False
        elif in_push and indent == 4:
            in_paths = line == "    paths:"
            if not in_paths and line != "    branches:":
                raise ReleaseError(f"{WORKFLOW} has a push filter the gate does not understand: {line.strip()}")
        elif in_paths:
            # Only spellings that GitHub's filter and git's glob pathspec read alike.
            item = re.fullmatch(r'      - "([A-Za-z0-9_./*-]+)"', line)
            if not item:
                raise ReleaseError(f"{WORKFLOW} has a path the gate does not understand: {line.strip()}")
            paths.append(item[1])
    if not paths:
        raise ReleaseError(f"{WORKFLOW} has no push path filter to qualify against")
    return paths


def qualifying_run(runs, same_inputs):
    """The newest finished main run whose inputs are the build commit's. A cancelled one says nothing."""
    for candidate in sorted(runs, key=lambda item: item["run_number"], reverse=True):
        if (candidate.get("path"), candidate.get("event"), candidate.get("head_branch")) != (
            WORKFLOW, "push", "main",
        ) or not same_inputs(candidate["head_sha"]):
            continue
        if candidate["status"] != "completed":
            raise ReleaseError(f"iOS CI run {candidate['id']} of these sources has not finished")
        if candidate["conclusion"] == "cancelled":
            continue
        if candidate["conclusion"] != "success":
            raise ReleaseError(f"iOS CI run {candidate['id']} of these sources did not pass")
        return candidate
    raise ReleaseError("no iOS CI run on main covers these sources")


def require_head(sha):
    """Re-running an old run would otherwise ship older code under a newer build number."""
    if not re.fullmatch(r"[0-9a-f]{40}", sha):
        raise ReleaseError("the commit must be a full lowercase SHA")
    remote = run(
        ["git", "ls-remote", "--exit-code", "origin", "refs/heads/main"],
        cwd=ROOT, capture_output=True, text=True, timeout=60,
    )
    head = remote.stdout.split()[0]
    if head != sha:
        raise ReleaseError(f"main is now {head}, not {sha}: dispatch the workflow again")


def gate(sha):
    require_head(sha)

    def git(*arguments):
        return subprocess.run(["git", *arguments], cwd=ROOT, capture_output=True, text=True)

    def ancestor(commit, of):
        return git("merge-base", "--is-ancestor", commit, of).returncode == 0

    workflow = git("show", f"{sha}:{WORKFLOW}")
    if workflow.returncode:
        raise ReleaseError(f"{WORKFLOW} is missing at {sha}")
    pathspecs = [f":(glob){path}" for path in ci_paths(workflow.stdout)]

    def same_inputs(commit):
        return ancestor(commit, sha) and git("diff", "--quiet", commit, sha, "--", *pathspecs).returncode == 0

    query = urllib.parse.urlencode({"event": "push", "branch": "main", "per_page": 100})
    listing = run(
        ["gh", "api", f"repos/{REPOSITORY}/actions/workflows/ios.yml/runs?{query}"],
        capture_output=True, text=True, timeout=60,
    )
    found = qualifying_run(json.loads(listing.stdout)["workflow_runs"], same_inputs)
    print(f"iOS CI run {found['id']} at {found['head_sha']} covers {sha}")


# --- archive ----------------------------------------------------------------------------------


def build_number(now=None):
    """UTC minutes as YYYYMMDDHHMM. Follows the building machine's clock, with nothing to store."""
    return (now or datetime.datetime.now(datetime.timezone.utc)).strftime("%Y%m%d%H%M")


def archive(path):
    if path.exists():
        raise ReleaseError(f"{path} already exists")
    markdown = ROOT / "scripts/build-ios-markdown.sh"
    if markdown.exists():
        run(["/bin/bash", str(markdown)], cwd=ROOT)
    run(["xcodegen", "generate"], cwd=PROJECT)
    number = build_number()
    run([
        "xcodebuild", "archive", "-project", "PhoenixMobile.xcodeproj", "-scheme", "PhoenixMobile",
        "-configuration", "Release", "-destination", "generic/platform=iOS", "-archivePath", str(path),
        f"CURRENT_PROJECT_VERSION={number}", "CODE_SIGNING_ALLOWED=NO", "CODE_SIGN_IDENTITY=",
    ], cwd=PROJECT)
    app = archived_app(path)
    check_app(app, number)
    print(f"archived build {number}: {path}")


def archived_app(path):
    return path / "Products/Applications/PhoenixMobile.app"


# --- checks -----------------------------------------------------------------------------------


def info_problems(info, number, marketing_version):
    expected = {
        "CFBundleIdentifier": BUNDLE_ID,
        "CFBundleShortVersionString": marketing_version,
        "CFBundleVersion": number,
        "ITSAppUsesNonExemptEncryption": False,
    }
    problems = [
        f"{key} is {info.get(key)!r}, not {value!r}" for key, value in expected.items() if info.get(key) != value
    ]
    sdk = re.fullmatch(r"iphoneos(\d+)\..*", str(info.get("DTSDKName")))
    if not sdk or int(sdk[1]) < MINIMUM_SDK:
        problems.append(f"built with SDK {info.get('DTSDKName')!r}; App Store Connect needs iOS {MINIMUM_SDK} or later")
    return problems


def selectors(otool_output):
    """The strings of `otool -v -s __TEXT __objc_methname`, whose lines are an address and a name."""
    return {
        line.split()[-1] for line in otool_output.splitlines()
        if re.match(r"[0-9a-f]{8,}\s+\S", line)
    }


def used_categories(symbols, selector_names):
    used = {category for category, names in REQUIRED_REASON_SYMBOLS.items() if names & symbols}
    used |= {category for category, names in REQUIRED_REASON_SELECTORS.items() if names & selector_names}
    return used


def privacy_problems(manifest, used):
    declared = {
        entry["NSPrivacyAccessedAPIType"]
        for entry in manifest.get("NSPrivacyAccessedAPITypes", [])
        if entry.get("NSPrivacyAccessedAPITypeReasons")
    }
    return [f"the binary uses {category}, which PrivacyInfo.xcprivacy does not declare" for category in sorted(used - declared)]


def debug_problems(binary):
    return [f"the binary contains Debug-only code: {marker.decode()}" for marker in DEBUG_MARKERS if marker in binary]


def check_app(app, number):
    binary = (app / "PhoenixMobile").read_bytes()
    nm = run(["xcrun", "nm", "-u", str(app / "PhoenixMobile")], capture_output=True, text=True)
    symbols = {line.split()[-1] for line in nm.stdout.splitlines() if line.strip()}
    otool = run(
        ["xcrun", "otool", "-v", "-s", "__TEXT", "__objc_methname", str(app / "PhoenixMobile")],
        capture_output=True, text=True,
    )
    project = (PROJECT / "project.yml").read_text()
    marketing_version = re.search(r'MARKETING_VERSION: "([0-9.]+)"', project)
    problems = info_problems(
        plistlib.loads((app / "Info.plist").read_bytes()), number, marketing_version and marketing_version[1]
    )
    manifest = app / "PrivacyInfo.xcprivacy"
    if manifest.exists():
        used = used_categories(symbols, selectors(otool.stdout))
        print("required-reason APIs in the binary:", ", ".join(sorted(used)) or "none")
        problems += privacy_problems(plistlib.loads(manifest.read_bytes()), used)
    else:
        problems.append("PrivacyInfo.xcprivacy is not in the app")
    problems += debug_problems(binary)
    if problems:
        raise ReleaseError("the app is not shippable:\n  " + "\n  ".join(problems))


def signature_problems(entitlements, details, team):
    expected = {
        "application-identifier": f"{team}.{BUNDLE_ID}",
        "com.apple.developer.team-identifier": team,
        "get-task-allow": False,
        "beta-reports-active": True,
    }
    problems = [
        f"entitlement {key} is missing or wrong" for key, value in expected.items()
        if entitlements.get(key) is not value and (isinstance(value, bool) or entitlements.get(key) != value)
    ]
    lines = details.splitlines()
    leaf = next((line for line in lines if line.startswith("Authority=")), "no authority")
    if not re.match(r"Authority=(Apple|iPhone) Distribution: ", leaf):
        problems.append("it is not signed by a distribution certificate")
    if f"TeamIdentifier={team}" not in lines:
        problems.append("it is signed by another team")
    return problems


# --- sign and ship ----------------------------------------------------------------------------


def credentials(environment):
    team = environment.get("APPLE_TEAM_ID", "")
    if not re.fullmatch(r"[A-Z0-9]{10}", team):
        raise ReleaseError("APPLE_TEAM_ID must be the 10-character team ID")
    key = [environment.get(name, "") for name in KEY_VARIABLES]
    if not any(key):
        if environment.get("GITHUB_ACTIONS"):
            raise ReleaseError("the App Store Connect key is missing from this environment")
        return team, None
    if not all(key):
        raise ReleaseError("set all or none of " + ", ".join(KEY_VARIABLES))
    if not re.fullmatch(r"[A-Z0-9]{10}", key[0]) or not re.fullmatch(r"[0-9A-Fa-f-]{36}", key[1]):
        raise ReleaseError("the App Store Connect key ID or issuer ID is malformed")
    return team, key


def export_options(team, destination):
    return {
        "method": "app-store-connect",
        "destination": destination,
        "signingStyle": "automatic",
        "teamID": team,
        "manageAppVersionAndBuildNumber": False,
        "testFlightInternalTestingOnly": True,
        "uploadSymbols": True,
    }


def export(path, team, key, destination, work):
    options = work / f"{destination}.plist"
    options.write_bytes(plistlib.dumps(export_options(team, destination)))
    command = [
        "xcodebuild", "-exportArchive", "-archivePath", str(path), "-exportPath", str(work / destination),
        "-exportOptionsPlist", str(options), "-allowProvisioningUpdates",
    ]
    if key:
        key_path = work / "key.p8"
        with open(os.open(key_path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w") as file:
            file.write(key[2].rstrip("\n") + "\n")
        command += [
            "-authenticationKeyPath", str(key_path), "-authenticationKeyID", key[0],
            "-authenticationKeyIssuerID", key[1],
        ]
    # xcodebuild needs none of these in its environment.
    environment = {name: value for name, value in os.environ.items() if name not in KEY_VARIABLES}
    run(command, env=environment)
    return work / destination


def ship(path, upload):
    team, key = credentials(os.environ)
    number = plistlib.loads((archived_app(path) / "Info.plist").read_bytes())["CFBundleVersion"]
    if not re.fullmatch(r"20\d{10}", number):
        raise ReleaseError("the archive's build number is not one this script makes")
    check_app(archived_app(path), number)
    with tempfile.TemporaryDirectory(dir=os.environ.get("RUNNER_TEMP")) as directory:
        work = Path(directory)
        packages = list(export(path, team, key, "export", work).glob("*.ipa"))
        if len(packages) != 1:
            raise ReleaseError(f"expected one IPA, found {len(packages)}")
        with zipfile.ZipFile(packages[0]) as package:
            package.extractall(work / "ipa")
        app = work / "ipa/Payload/PhoenixMobile.app"
        check_app(app, number)
        run(["codesign", "--verify", "--strict", str(app)])
        signed = run(["codesign", "-d", "--entitlements", "-", "--xml", str(app)], capture_output=True)
        details = run(["codesign", "-d", "--verbose=4", str(app)], capture_output=True, text=True)
        if problems := signature_problems(plistlib.loads(signed.stdout), details.stderr, team):
            raise ReleaseError("the signature is not for distribution: " + ", ".join(problems))
        print(f"build {number} exports and is signed for TestFlight")
        if upload:
            export(path, team, key, "upload", work)
            print(f"build {number} uploaded; App Store Connect now processes it")


def main(arguments):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("command", choices=["gate", "head", "archive", "validate", "upload"])
    parser.add_argument("target", help="a commit SHA for gate and head, an .xcarchive path otherwise")
    options = parser.parse_args(arguments)
    if options.command == "gate":
        gate(options.target)
        return
    if options.command == "head":
        require_head(options.target)
        return
    path = Path(options.target).resolve()
    if path.suffix != ".xcarchive":
        raise ReleaseError("the archive path must end in .xcarchive")
    if options.command == "archive":
        archive(path)
    else:
        ship(path, upload=options.command == "upload")


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except ReleaseError as error:
        print(f"error: {error}", file=sys.stderr)
        raise SystemExit(1) from error
