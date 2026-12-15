#!/usr/bin/env python3
"""Archive, check and ship the iOS app to TestFlight. Used by CI and by hand; see ios/README.md.

  ios_release.py gate SHA              the commit is the head of main and its iOS CI passed
  ios_release.py head SHA              the commit is still the head of main
  ios_release.py archive ARCHIVE       build an unsigned Release archive and check it
  ios_release.py validate ARCHIVE      sign and export it, check the result, upload nothing
  ios_release.py upload ARCHIVE        validate, then upload to TestFlight
  ios_release.py test DERIVED_DATA     run the unit and fixture UI schemes on a simulator of their own
  ios_release.py local validate        gate, run the unit and fixture tests, archive and validate the
  ios_release.py local upload          head of main in a new checkout, and upload it
  ios_release.py notes SINCE           what changed in the app between two commits, SINCE and HEAD

Signing needs APPLE_TEAM_ID. With APP_STORE_CONNECT_KEY_ID, APP_STORE_CONNECT_ISSUER_ID and
APP_STORE_CONNECT_API_KEY it signs with that key; with none of the three, as the Xcode account.
"""

import argparse
import datetime
import json
import os
import plistlib
import re
import shlex
import shutil
import signal
import stat
import struct
import subprocess
import sys
import tempfile
import threading
import uuid
import urllib.parse
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PROJECT = ROOT / "ios/PhoenixMobile"
REPOSITORY = "scottopell/phoenix-ide"
WORKFLOW = ".github/workflows/apple-main.yml"
IOS_WORKFLOW = ".github/workflows/ios.yml"
MAIN_SUITE_WORKFLOW = ".github/workflows/apple-main-suite.yml"
IOS_JOB = re.compile(
    r"ios / Validate ios at (?P<source>[0-9a-f]{40}) / "
    r"(?P<suite>unit|fixture) tests \(simulator\) — (?P=source)"
)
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


# Export runs rsync by name against Apple's own: a MacPorts or Homebrew one first in PATH breaks it.
XCODE_PATH = "/usr/bin:/bin:/usr/sbin:/sbin"
READ_AFTER_EXIT = 5
STEP_GRACE = 180  # a step first stops its own command, for up to 60, then deletes its simulator
RELEASES = Path.home() / "Library/Developer/PhoenixReleases"


class ReleaseError(Exception):
    pass


def run(command, **options):
    try:
        return subprocess.run(command, check=True, **options)
    except (subprocess.CalledProcessError, OSError) as error:
        raise ReleaseError(f"{command[0]} {command[1]} failed: {error}") from error


def supervise(command, on_line=None, grace=30, **options):
    """Run a command in a process group of its own, and take the group down with us."""
    reading = {"stdout": subprocess.PIPE, "stderr": subprocess.STDOUT, "text": True, "errors": "replace"}
    process = subprocess.Popen(
        command, start_new_session=True, **(reading if on_line else {}), **options)
    failures = []

    def read():
        for line in process.stdout:  # to the end whatever happens: a full pipe would hang the command
            try:
                if not failures:
                    on_line(line)
            except Exception as error:
                failures.append(error)

    reader = threading.Thread(target=read, daemon=True)
    try:
        if on_line:
            reader.start()
        process.wait()
    except BaseException:
        for kill in (signal.SIGTERM, signal.SIGKILL):
            try:
                os.killpg(process.pid, kill)
            except (ProcessLookupError, PermissionError):  # gone, or only a zombie is left
                pass
            try:
                process.wait(timeout=grace)
                break
            except subprocess.TimeoutExpired:
                continue
        raise
    if on_line:
        reader.join(timeout=READ_AFTER_EXIT)  # a process it left behind can hold the pipe open
        if not reader.is_alive():
            process.stdout.close()
        if failures:
            raise ReleaseError(f"the output of {command[0]} could not be shown: {failures[0]}") from failures[0]
    return process.returncode


def xcodebuild(arguments, **options):
    """Shows the output as it comes. A failure carries its last errors, not the command line."""
    lines = []

    def show(line):
        print(line, end="", flush=True)
        lines.append(line.rstrip("\n"))

    environment = os.environ | {"PATH": XCODE_PATH}
    if supervise(["/usr/bin/xcodebuild", *arguments], show, env=environment, **options):
        raise ReleaseError(xcodebuild_failure(arguments[0], lines))


def without_invocation(lines):
    """xcodebuild first repeats its command line, the key ID included, in an indented block."""
    kept, inside = [], False
    for line in lines:
        if line.startswith("Command line invocation:"):
            inside = True
        elif not inside or not line.startswith(" "):
            inside = False
            kept.append(line)
    return kept


def xcodebuild_failure(action, lines):
    lines = without_invocation(lines)
    errors = [line.strip() for line in lines if re.search(r"\berror:", line)] or [line.strip() for line in lines[-5:]]
    message = [f"xcodebuild {action} failed:", *(f"  {line}" for line in list(dict.fromkeys(errors))[-8:])]
    if any("No Accounts" in line or "missing Xcode-Token" in line for line in lines):
        message.append("Xcode gave no account. Open Xcode > Settings > Accounts, even if Xcode is already open, and")
        message.append("try again; sign in there only if the account is missing.")
    logs = [found[0] for line in lines if (found := re.search(r"/[^\"]*\.xcdistributionlogs", line))]
    if logs:
        message.append(f"logs: {logs[-1]}")
    return "\n".join(message)


# --- gate -------------------------------------------------------------------------------------


def ios_inputs_changed(base, head):
    try:
        if __package__:
            from .apple_ci_impact import compare
        else:
            from apple_ci_impact import compare
    except ModuleNotFoundError as error:
        if error.name == "tomllib":
            raise ReleaseError("iOS CI comparison requires Python 3.11 or later") from error
        raise
    impact = compare(base, head, cwd=ROOT)
    return not impact.complete or "ios" in impact.suites


def qualifying_run(runs, list_jobs, same_inputs):
    """Use the latest actual iOS execution, not the delivery order of workflow events."""
    eligible = [run for run in runs if run.get("path") == WORKFLOW and run.get("head_branch") == "main"
                and run.get("event") in {"push", "workflow_dispatch"}]
    latest = None
    # An active workflow's updated_at can predate its currently running jobs.
    # Completed workflows cannot contain a job completed after updated_at.
    for candidate in sorted(eligible, key=lambda run: (run["status"] != "completed", run["updated_at"]), reverse=True):
        if candidate["status"] == "completed" and latest and candidate["updated_at"] < latest[0][0]:
            break

        desc = f"iOS CI run {candidate['id']}"
        coverage, jobs = {}, {}
        for job in list_jobs(candidate["id"]):
            if not (match := IOS_JOB.fullmatch(job["name"])):
                continue
            source, suite = match.groups()
            if source not in coverage:
                coverage[source] = same_inputs(source, candidate["head_sha"])
            if not coverage[source]:
                continue
            attempts = jobs.setdefault(suite, {})
            attempt = job["run_attempt"]
            if type(attempt) is not int or attempt <= 0 or attempt in attempts:
                raise ReleaseError(f"{desc} has invalid {suite} attempts at {source}")
            attempts[attempt] = source, job

        effective = {}
        for suite, attempts in jobs.items():
            for _, (source, job) in sorted(attempts.items(), reverse=True):
                if job["status"] != "completed":
                    raise ReleaseError(f"{desc} at {source}: {suite} has not finished")
                if job["conclusion"] not in {"cancelled", "skipped"}:
                    effective[suite] = source, job
                    break
        if not effective:
            continue
        failed = next(((suite, source, job["conclusion"]) for suite, (source, job) in effective.items()
                       if job["conclusion"] != "success"), None)
        if failed:
            suite, source, conclusion = failed
            error = f"{desc} at {source}: {suite} did not pass ({conclusion})"
        elif effective.keys() == {"unit", "fixture"}:
            error = None
        elif effective.keys() == jobs.keys() and candidate["conclusion"] != "cancelled":
            error = f"{desc} has no result for both iOS jobs"
        else:
            continue  # Incomplete cancellation is not a new test verdict.
        times = [job["completed_at"] for _, job in effective.values()]
        if any(not isinstance(time, str) or not time for time in times):
            raise ReleaseError(f"{desc} has an unknown completion time")
        order = (max(times), candidate["run_number"])
        if latest is None or order > latest[0]:
            latest = order, error, candidate, {suite: source for suite, (source, _) in effective.items()}
    if latest:
        _, error, run, sources = latest
        if error:
            raise ReleaseError(error)
        return run, sources
    raise ReleaseError("no iOS CI run on main covers these sources; both Apple Main iOS jobs must pass")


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
        return subprocess.run(["git", "--no-replace-objects", *arguments], cwd=ROOT, capture_output=True, text=True)

    def same_inputs(source, trigger):
        # Actions loads both workflow definitions from the triggering commit even
        # if the jobs check out a different source commit.
        return (
            re.fullmatch(r"[0-9a-f]{40}", trigger) is not None
            and git("merge-base", "--is-ancestor", source, sha).returncode == 0
            and git("diff", "--quiet", trigger, source, "--", WORKFLOW, MAIN_SUITE_WORKFLOW, IOS_WORKFLOW).returncode == 0
            and not ios_inputs_changed(source, sha)
        )

    def api_list(endpoint, field):
        listing = run(
            ["gh", "api", "--hostname", "github.com", "--paginate", "--slurp", f"repos/{REPOSITORY}/actions/{endpoint}"],
            capture_output=True, text=True, timeout=60,
        )
        return [item for page in json.loads(listing.stdout) for item in page[field]]

    def list_jobs(run_id):
        if type(run_id) is not int or run_id <= 0:
            raise ReleaseError("GitHub returned an invalid Apple Main run ID")
        # Rerunning only failed jobs need not run both iOS jobs again.
        return api_list(f"runs/{run_id}/jobs?filter=all&per_page=100", "jobs")

    query = urllib.parse.urlencode({"branch": "main", "per_page": 100})
    listing = api_list(f"workflows/{Path(WORKFLOW).name}/runs?{query}", "workflow_runs")
    found, sources = qualifying_run(listing, list_jobs, same_inputs)
    print(f"iOS CI run {found['id']} (unit at {sources['unit']}; fixture at {sources['fixture']}) covers {sha}")


# --- archive ----------------------------------------------------------------------------------


def build_number(now=None):
    """UTC minutes as YYYYMMDDHHMM. Follows the building machine's clock, with nothing to store."""
    return (now or datetime.datetime.now(datetime.timezone.utc)).strftime("%Y%m%d%H%M")


def generate():
    markdown = ROOT / "scripts/build-ios-markdown.sh"
    if markdown.exists():
        run(["/bin/bash", str(markdown)], cwd=ROOT)
    run(["xcodegen", "generate"], cwd=PROJECT)


def archive(path):
    if path.exists():
        raise ReleaseError(f"{path} already exists")
    generate()
    number = build_number()
    xcodebuild([
        "archive", "-project", "PhoenixMobile.xcodeproj", "-scheme", "PhoenixMobile",
        "-configuration", "Release", "-destination", "generic/platform=iOS", "-archivePath", str(path),
        f"CURRENT_PROJECT_VERSION={number}", "CODE_SIGNING_ALLOWED=NO", "CODE_SIGN_IDENTITY=",
    ], cwd=PROJECT)
    check_archive(path, number)
    check_app(archived_app(path), number)
    print(f"archived build {number}: {path}")


def archived_app(path):
    return path / "Products/Applications/PhoenixMobile.app"


# --- checks: the archive as data ----------------------------------------------------------------
# The build job ran third-party code, so nothing here may follow, load or run what it left, and
# xcodebuild gets the archive, with the key, only if it holds one plain app and nothing to sign with it.

NESTED_CODE_FOLDERS = {"plugins", "extensions", "watch", "frameworks", "xpcservices", "appclips", "systemextensions"}
NESTED_BUNDLES = (".app", ".appex", ".framework", ".xpc", ".bundle", ".dylib")
SIGNING_FILES = {"_codesignature", "embedded.mobileprovision"}
MACH_O_MAGICS = {
    bytes.fromhex(magic)
    for magic in ("feedface", "feedfacf", "cefaedfe", "cffaedfe", "cafebabe", "bebafeca", "cafebabf", "bfbafeca")
}
MH_EXECUTE, MH_DSYM = 2, 10
BITCODE_MAGICS = {bytes.fromhex("dec0170b"), bytes.fromhex("4243c0de")}
LC_SEGMENT_64, LC_CODE_SIGNATURE = 0x19, 0x1D


def is_code(content):
    return content[:4] in MACH_O_MAGICS | BITCODE_MAGICS or content[:8] == b"!<arch>\n"


def mach_o(content):
    """The file type, load commands and section names of a thin 64-bit arm64 Mach-O."""
    try:
        magic, cpu, _, file_type, count, _, _, _ = struct.unpack_from("<8I", content)
        if (magic, cpu) != (0xFEEDFACF, 0x0100000C):
            raise ReleaseError("not a thin arm64 Mach-O")
        commands, sections, offset = set(), set(), 32
        for _ in range(count):
            command, size = struct.unpack_from("<2I", content, offset)
            if size < 8:
                raise ReleaseError("malformed Mach-O")
            commands.add(command)
            if command == LC_SEGMENT_64:
                (section_count,) = struct.unpack_from("<I", content, offset + 64)
                for index in range(section_count):
                    (name,) = struct.unpack_from("16s", content, offset + 72 + 80 * index)
                    sections.add(name.split(b"\0", 1)[0].decode("latin-1"))
            offset += size
    except struct.error as error:
        raise ReleaseError("malformed Mach-O") from error
    return file_type, commands, sections


def tree(root):
    """Every path under root, depth first, without following a link."""
    for entry in sorted(os.scandir(root), key=lambda item: item.name):
        yield Path(entry.path)
        if entry.is_dir(follow_symlinks=False):
            yield from tree(entry.path)


def irregular(root):
    return [
        f"{path.relative_to(root.parent)} is not a plain file or folder"
        for path in [root, *tree(root)]
        if not (stat.S_ISREG(path.lstat().st_mode) or stat.S_ISDIR(path.lstat().st_mode))
    ]


def nested_code_problems(app, signed):
    problems = []
    for path in tree(app):
        name, relative = path.name.lower(), path.relative_to(app)
        signing = name in SIGNING_FILES
        if name in NESTED_CODE_FOLDERS or name.endswith(NESTED_BUNDLES):
            problems.append(f"the app contains {relative}")
        elif re.fullmatch(r"info(-.*|~.*)?\.plist", name) and relative != Path("Info.plist"):
            problems.append(f"the app contains another Info.plist: {relative}")
        elif name.endswith((".xcent", ".entitlements")) or (
            signing and (not signed or path.parent != app)
        ):
            problems.append(f"the app carries signing data: {relative}")
        elif path.is_file() and relative != Path("PhoenixMobile"):
            with path.open("rb") as file:
                if is_code(file.read(8)):
                    problems.append(f"the app contains code besides its executable: {relative}")
    return problems


def executable_problems(content):
    try:
        file_type, commands, sections = mach_o(content)
    except ReleaseError as error:
        return [f"the executable is refused: {error}"]
    problems = []
    if file_type != MH_EXECUTE:
        problems.append("the executable is not one")
    if LC_CODE_SIGNATURE in commands:
        problems.append("the executable is already signed")
    if sections & {"__entitlements", "__ents_der"}:
        problems.append("the executable embeds entitlements")
    return problems


def dsym_problems(folder):
    problems = []
    for path in tree(folder):
        if not path.is_file():
            continue
        content = path.read_bytes()
        if is_code(content):
            try:
                symbols = mach_o(content)[0] == MH_DSYM
            except ReleaseError:
                symbols = False
            if not symbols:
                problems.append(f"{path.relative_to(folder)} is code, not debug symbols")
    return problems


def only(folder, allowed, required):
    names = {path.name for path in folder.iterdir()} if folder.is_dir() else set()
    if not required <= names <= allowed:
        return [f"{folder.name} holds {sorted(names)}, not {sorted(allowed)}"]
    return []


def archive_problems(path, number):
    if not path.is_symlink() and not path.is_dir():
        return ["it is not a folder"]
    # First, so that nothing below can be led out of the archive.
    if problems := irregular(path):
        return problems
    app = archived_app(path)
    problems = (
        only(path, {"Info.plist", "Products", "dSYMs"}, {"Info.plist", "Products"})
        + only(path / "Products", {"Applications"}, {"Applications"})
        + only(path / "Products/Applications", {"PhoenixMobile.app"}, {"PhoenixMobile.app"})
    )
    if (path / "dSYMs").exists():
        problems += only(path / "dSYMs", {"PhoenixMobile.app.dSYM"}, set())
    for plist in (path / "Info.plist", app / "Info.plist", app / "PhoenixMobile"):
        if not plist.is_file():
            problems.append(f"{plist.relative_to(path)} is missing")
    if problems:
        return problems
    try:
        properties = plistlib.loads((path / "Info.plist").read_bytes()).get("ApplicationProperties", {})
        info = plistlib.loads((app / "Info.plist").read_bytes())
    except (plistlib.InvalidFileException, ValueError, AttributeError) as error:
        return [f"an Info.plist is malformed: {error}"]
    for key, value in {
        "ApplicationPath": "Applications/PhoenixMobile.app", "CFBundleIdentifier": BUNDLE_ID, "CFBundleVersion": number,
    }.items():
        if properties.get(key) != value:
            problems.append(f"the archive's {key} is {properties.get(key)!r}, not {value!r}")
    for key, value in {"CFBundleIdentifier": BUNDLE_ID, "CFBundleExecutable": "PhoenixMobile"}.items():
        if info.get(key) != value:
            problems.append(f"the app's {key} is {info.get(key)!r}, not {value!r}")
    # A platform suffix would override the key that was just checked.
    for key in info:
        if re.match(r"(CFBundleIdentifier|CFBundleExecutable|CFBundleVersion)[-~]", key):
            problems.append(f"the app's Info.plist has {key}")
    problems += nested_code_problems(app, signed=False)
    problems += executable_problems((app / "PhoenixMobile").read_bytes())
    if (path / "dSYMs").exists():
        problems += dsym_problems(path / "dSYMs")
    return problems


def check_archive(path, number):
    if problems := archive_problems(path, number):
        raise ReleaseError("the archive is refused:\n  " + "\n  ".join(problems))


def archive_number(path):
    """The build number the archive claims, read without following a link."""
    info = path / "Info.plist"
    if path.is_symlink() or info.is_symlink() or not info.is_file():
        raise ReleaseError("the archive has no plain Info.plist")
    try:
        number = plistlib.loads(info.read_bytes())["ApplicationProperties"]["CFBundleVersion"]
    except (plistlib.InvalidFileException, ValueError, KeyError, TypeError) as error:
        raise ReleaseError("the archive's Info.plist is malformed") from error
    if not re.fullmatch(r"20\d{10}", str(number)):
        raise ReleaseError("the archive's build number is not one this script makes")
    return number


# --- checks: the app ----------------------------------------------------------------------------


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
    if extra := sorted(set(entitlements) - set(expected)):
        problems.append("unexpected entitlements: " + ", ".join(extra))
    lines = details.splitlines()
    leaf = next((line for line in lines if line.startswith("Authority=")), "no authority")
    if not re.match(r"Authority=(Apple|iPhone) Distribution: ", leaf):
        problems.append("it is not signed by a distribution certificate")
    if f"TeamIdentifier={team}" not in lines:
        problems.append("it is signed by another team")
    return problems


# --- sign and ship ----------------------------------------------------------------------------


def credentials(environment):
    """Takes the key out of the environment, so that no child process inherits it."""
    team = environment.get("APPLE_TEAM_ID", "")
    if not re.fullmatch(r"[A-Z0-9]{10}", team):
        raise ReleaseError("APPLE_TEAM_ID must be the 10-character team ID")
    key = [environment.pop(name, "") for name in KEY_VARIABLES]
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
        "-exportArchive", "-archivePath", str(path), "-exportPath", str(work / destination),
        "-exportOptionsPlist", str(options), "-allowProvisioningUpdates",
    ]
    key_path = work / "key.p8"
    if key:
        command += [
            "-authenticationKeyPath", str(key_path), "-authenticationKeyID", key[0],
            "-authenticationKeyIssuerID", key[1],
        ]
    try:
        if key:
            with open(os.open(key_path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w") as file:
                file.write(key[2].rstrip("\n") + "\n")
        xcodebuild(command)
    finally:
        key_path.unlink(missing_ok=True)
    return work / destination


def ship(path, upload):
    team, key = credentials(os.environ)
    number = archive_number(path)
    check_archive(path, number)
    # Extended attributes are not part of what was checked, and codesign refuses some.
    run(["/usr/bin/xattr", "-cr", str(path)])
    check_app(archived_app(path), number)
    work = Path(tempfile.mkdtemp(dir=os.environ.get("RUNNER_TEMP")))
    try:
        packages = list(export(path, team, key, "export", work).glob("*.ipa"))
        if len(packages) != 1:
            raise ReleaseError(f"expected one IPA, found {len(packages)}")
        with zipfile.ZipFile(packages[0]) as package:
            package.extractall(work / "ipa")
        app = work / "ipa/Payload/PhoenixMobile.app"
        problems = only(work / "ipa/Payload", {app.name}, {app.name}) + nested_code_problems(app, signed=True)
        if problems:
            raise ReleaseError("the exported app is refused:\n  " + "\n  ".join(problems))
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
    finally:
        # Not a reason to fail: the key is already gone, and the upload may have succeeded.
        shutil.rmtree(work, ignore_errors=True)


# --- by hand ------------------------------------------------------------------------------------


def git_output(*arguments):
    return run(["git", *arguments], cwd=ROOT, capture_output=True, text=True).stdout


def notes(since):
    """What to test: the subjects of the commits since then that touch what iOS CI covers."""
    if not re.fullmatch(r"[0-9a-f]{7,40}", since):
        raise ReleaseError("SINCE must be a commit SHA")
    commits = git_output("log", "--no-merges", "--format=%H%x00%P%x00%s", f"{since}..HEAD")
    subjects = []
    for line in commits.rstrip("\n").split("\n") if commits else ():
        commit, parent, subject = line.split("\0", 2)
        if not parent or ios_inputs_changed(parent, commit):
            subjects.append(subject)
    return "\n".join(subjects) or "No app changes."


def simulator_runtime(listing, sdk):
    """The installed iOS runtime of Xcode's SDK and its newest plain iPhone, from `simctl list -j`."""
    for runtime in listing["runtimes"]:
        version = ".".join(runtime.get("version", "").split(".")[:2])
        if runtime.get("isAvailable") and runtime.get("platform") == "iOS" and version == sdk:
            phones = [
                (int(model[1]), bool(model[2]), item["identifier"]) for item in runtime["supportedDeviceTypes"]
                if (model := re.fullmatch(r"iPhone (\d+)( Pro)?", item["name"]))
            ]
            if phones:
                return runtime["identifier"], max(phones)[2]
    raise ReleaseError(f"the iOS {sdk} simulator is not installed: Xcode > Settings > Components")


def test(derived_data):
    """Both schemes iOS CI runs, on a simulator made for this: the tests clear the app's settings."""
    generate()
    sdk = run(
        ["/usr/bin/xcrun", "--sdk", "iphonesimulator", "--show-sdk-version"], capture_output=True, text=True)
    runtime, phone = simulator_runtime(json.loads(
        run(["/usr/bin/xcrun", "simctl", "list", "-j", "runtimes"], capture_output=True, text=True).stdout),
        sdk.stdout.strip())
    name = f"phoenix-release-{uuid.uuid4()}"
    created = run(
        ["/usr/bin/xcrun", "simctl", "create", name, phone, runtime], capture_output=True, text=True)
    device = created.stdout.strip()
    try:
        for scheme in ("PhoenixMobile", "PhoenixMobileFixtures"):
            xcodebuild([
                "test", "-project", "PhoenixMobile.xcodeproj", "-scheme", scheme,
                "-destination", f"platform=iOS Simulator,id={device}", "-derivedDataPath", str(derived_data),
                "CODE_SIGNING_ALLOWED=NO", "CODE_SIGN_IDENTITY=",
            ], cwd=PROJECT)
    finally:
        for command in ("shutdown", "delete"):  # a shutdown that was not needed fails
            subprocess.run(["/usr/bin/xcrun", "simctl", command, device], capture_output=True)


def step(source, command, target, keep_key=False):
    """Run one command of the built commit's own script. Only shipping gets the key."""
    environment = {
        name: value for name, value in os.environ.items()
        if name != "CARGO_TARGET_DIR" and (keep_key or name not in KEY_VARIABLES)
    }
    script = source / "scripts/ios_release.py"
    if supervise([sys.executable, "-I", str(script), command, str(target)], env=environment, grace=STEP_GRACE):
        raise ReleaseError(f"{command} failed, see above")


def remove_checkout(source):
    """Never `git worktree prune`: it also drops the record, index and reflog of every other
    worktree that is missing at the moment."""
    shutil.rmtree(source, ignore_errors=True)
    subprocess.run(["git", "worktree", "remove", "--force", str(source)], cwd=ROOT, capture_output=True)


def local(mode):
    """The hosted workflow's gate and steps, signed with the Xcode account.

    Everything is built from a new checkout of the commit: the one this runs in can
    change during the tests, and holds ignored files that the commit does not.
    """
    if mode not in ("validate", "upload"):
        raise ReleaseError("local takes validate or upload")
    team = os.environ.get("APPLE_TEAM_ID", "")
    if not re.fullmatch(r"[A-Z0-9]{10}", team):
        raise ReleaseError("APPLE_TEAM_ID must be the 10-character team ID")  # before a long build
    sha = git_output("rev-parse", "HEAD").strip()
    gate(sha)
    directory = RELEASES / f"{build_number()}-{sha[:9]}-{uuid.uuid4().hex[:6]}"
    directory.mkdir(parents=True)
    source, path = directory / "source", directory / "PhoenixMobile.xcarchive"
    try:
        git_output("-c", "core.hooksPath=/dev/null", "worktree", "add", "--detach", str(source), sha)
        step(source, "test", directory / "DerivedData")
        step(source, "archive", path)
        print(f"archive kept at {path}")
        require_head(sha)
        try:
            step(source, mode, path, keep_key=True)
        except ReleaseError as error:
            raise ReleaseError(
                f"{error}\nTo go on from the archive, which skips the gate and the tests:\n"
                f"  APPLE_TEAM_ID={team} python3 scripts/ios_release.py {mode} {shlex.quote(str(path))}") from error
    finally:
        remove_checkout(source)
        shutil.rmtree(directory / "DerivedData", ignore_errors=True)
        if not path.exists():
            shutil.rmtree(directory, ignore_errors=True)
    print(f"built from {sha}; for What to Test, run: ios_release.py notes SHA_OF_THE_LAST_BUILD")


def stop(number, _):
    sys.exit(128 + number)


def main(arguments):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("command", choices=["gate", "head", "archive", "validate", "upload", "test", "local", "notes"])
    parser.add_argument("target", help="a commit SHA for gate and head, validate or upload for local, an .xcarchive path otherwise")
    options = parser.parse_args(arguments)
    if options.command == "gate":
        gate(options.target)
        return
    if options.command == "head":
        require_head(options.target)
        return
    if options.command == "local":
        local(options.target)
        return
    if options.command == "test":
        test(Path(os.path.abspath(options.target)))
        return
    if options.command == "notes":
        print(notes(options.target))
        return
    path = Path(os.path.abspath(options.target))  # resolve() would follow a symlinked archive
    if path.suffix != ".xcarchive":
        raise ReleaseError("the archive path must end in .xcarchive")
    if options.command == "archive":
        archive(path)
    else:
        ship(path, upload=options.command == "upload")


if __name__ == "__main__":
    for number in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(number, stop)
    try:
        main(sys.argv[1:])
    except ReleaseError as error:
        print(f"error: {error}", file=sys.stderr)
        raise SystemExit(1) from error
