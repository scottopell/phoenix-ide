import datetime
import json
import plistlib
import os
import re
import stat
import struct
import subprocess
import tempfile
import textwrap
import time
import unittest
from pathlib import Path
from unittest import mock

from scripts import ios_release as release

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = (ROOT / ".github/workflows/ios-testflight.yml").read_text()
IOS_WORKFLOW = (ROOT / release.IOS_WORKFLOW).read_text()
SHA = "a" * 40
OTHER_SHA = "b" * 40
TEAM = "ABCDE12345"
KEY = {
    "APP_STORE_CONNECT_KEY_ID": "KEYID12345",
    "APP_STORE_CONNECT_ISSUER_ID": "00000000-0000-0000-0000-000000000000",
    "APP_STORE_CONNECT_API_KEY": "key contents",
}


def ci_run(number, **changes):
    return {
        "id": number, "run_number": number, "path": release.WORKFLOW, "event": "push",
        "head_branch": "main", "head_sha": SHA, "status": "completed", "conclusion": "success",
        "updated_at": f"2026-12-15T00:00:{number:02d}Z",
    } | changes


def ci_job(suite, source=SHA, **changes):
    return {
        "name": f"ios / Validate ios at {source} / {suite} tests (simulator) — {source}", "run_attempt": 1,
        "status": "completed", "conclusion": "success", "completed_at": "2026-12-15T00:00:01Z",
    } | changes


def ci_pair(source=SHA):
    return [ci_job("unit", source), ci_job("fixture", source)]


def git_at(directory):
    def git(*arguments):
        return subprocess.run(
            ["git", "-c", "user.email=test@example.invalid", "-c", "user.name=Test",
             "-c", "commit.gpgsign=false", *arguments],
            cwd=directory, text=True, capture_output=True, check=True,
        ).stdout.strip()

    git("init", "--quiet", "--template=", "--initial-branch=main")
    return git


def git_commit(git, files, subject):
    root = Path(git("rev-parse", "--show-toplevel"))
    for name, content in files.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content)
    git("add", "-A")
    git("commit", "-m", subject)
    return git("rev-parse", "HEAD")


class GateTests(unittest.TestCase):
    def qualify(self, *runs, jobs=None, same=lambda source, _: source == SHA):
        by_run = {} if jobs is None else jobs
        return release.qualifying_run(runs, lambda run_id: by_run.get(run_id, ci_pair()), same)

    def test_newest_run_of_the_same_sources_decides(self):
        failed = [ci_job("unit"), ci_job("fixture", conclusion="failure")]
        run, sources = self.qualify(ci_run(1), ci_run(3, conclusion="failure"), ci_run(2), jobs={2: failed})
        self.assertEqual((run["id"], sources), (3, {"unit": SHA, "fixture": SHA}))
        with self.assertRaisesRegex(release.ReleaseError, "run 2 .*fixture did not pass"):
            self.qualify(ci_run(1), ci_run(2), jobs={2: failed})

    def test_older_event_validating_later_takes_precedence_over_a_newer_green_run(self):
        later = "2026-12-15T00:00:09Z"
        failed_later = [*ci_pair(), ci_job("unit", OTHER_SHA, run_attempt=2, conclusion="failure", completed_at=later)]
        with self.assertRaisesRegex(release.ReleaseError, f"run 1 at {OTHER_SHA}: unit did not pass"):
            self.qualify(ci_run(1, updated_at=later), ci_run(2, event="workflow_dispatch"),
                         jobs={1: failed_later}, same=lambda *_: True)

    def test_a_late_workflow_update_is_not_a_late_ios_verdict(self):
        failed = [ci_job("unit", conclusion="failure", completed_at="2026-12-15T00:00:03Z"), ci_job("fixture")]
        with self.assertRaisesRegex(release.ReleaseError, "run 3 .*unit did not pass"):
            self.qualify(ci_run(3), ci_run(4), jobs={3: failed})

    def test_older_completed_workflows_do_not_need_more_job_api_calls(self):
        scanned = mock.Mock(return_value=[
            ci_job("unit", completed_at="2026-12-15T00:00:03Z"), ci_job("fixture"),
        ])
        run, _ = release.qualifying_run([ci_run(1), ci_run(2), ci_run(3)], scanned, lambda *_: True)
        self.assertEqual(run["id"], 3)
        scanned.assert_called_once_with(3)

    def test_newest_observed_failure_is_not_hidden_by_a_cancellation(self):
        failed = [ci_job("unit", conclusion="failure"), ci_job("fixture", conclusion="cancelled")]
        with self.assertRaisesRegex(release.ReleaseError, "run 2 .*unit did not pass"):
            self.qualify(ci_run(1), ci_run(2, conclusion="cancelled"), jobs={2: failed})

    def test_partial_reruns_preserve_the_other_job_and_a_cancellation_does_not_erase_failure(self):
        first = [ci_job("unit"), ci_job("fixture", conclusion="failure")]
        with self.assertRaisesRegex(release.ReleaseError, "fixture did not pass"):
            self.qualify(ci_run(1), jobs={1: [*first, ci_job("fixture", run_attempt=2, conclusion="cancelled")]})
        run, sources = self.qualify(ci_run(1), jobs={1: [ci_job("fixture", run_attempt=2), *first]})
        self.assertEqual((run["id"], sources), (1, {"unit": SHA, "fixture": SHA}))

    def test_a_partial_rerun_reuses_a_passing_job_at_an_equivalent_sha(self):
        first = [ci_job("unit"), ci_job("fixture", conclusion="failure")]
        second = ci_job("fixture", OTHER_SHA, run_attempt=2)
        run, sources = self.qualify(ci_run(1), jobs={1: [second, *first]}, same=lambda *_: True)
        self.assertEqual((run["id"], sources), (1, {"unit": SHA, "fixture": OTHER_SHA}))
        with self.assertRaisesRegex(release.ReleaseError, "fixture did not pass"):
            self.qualify(ci_run(1), jobs={1: [*first, second]})
        with self.assertRaisesRegex(release.ReleaseError, "fixture did not pass"):
            self.qualify(ci_run(1), jobs={1: [*first, second | {"conclusion": "cancelled"}]}, same=lambda *_: True)
        with self.assertRaisesRegex(release.ReleaseError, f"{OTHER_SHA}: fixture has not finished"):
            self.qualify(ci_run(1), jobs={1: [*first, second | {"status": "in_progress", "conclusion": None}]},
                         same=lambda *_: True)

    def test_other_sources_do_not_count_and_the_trigger_sha_is_not_the_tested_source(self):
        mismatched = [ci_job("unit", OTHER_SHA, conclusion="failure"), ci_job("fixture", OTHER_SHA)]
        run, sources = self.qualify(ci_run(1, head_sha=OTHER_SHA), ci_run(2), jobs={2: mismatched})
        self.assertEqual((run["id"], sources), (1, {"unit": SHA, "fixture": SHA}))
        with self.assertRaisesRegex(release.ReleaseError, "no iOS CI run"):
            self.qualify(ci_run(2, head_sha=SHA), jobs={2: mismatched})

    def test_green_workflow_without_two_genuine_jobs_does_not_qualify(self):
        for jobs in (
            [],
            [ci_job("unit")],
            [ci_job("unit"), ci_job("fixture", OTHER_SHA)],
            [ci_job("unit"), ci_job("fixture", SHA[:7])],
            [ci_job("unit", name="ios"), ci_job("fixture", name="fixture tests (simulator)")],
            [ci_job("unit"), ci_job("fixture", name=f"other / fixture tests (simulator) — {SHA}")],
            [ci_job("unit"), ci_job("fixture", name=f"ios / Validate ios at {OTHER_SHA} / fixture tests (simulator) — {SHA}")],
            [ci_job("unit", conclusion="skipped"), ci_job("fixture", conclusion="skipped")],
        ):
            with self.subTest(jobs=jobs), self.assertRaisesRegex(release.ReleaseError, "no iOS CI|no result for both"):
                self.qualify(ci_run(1), jobs={1: jobs})
        with self.assertRaisesRegex(release.ReleaseError, "no result for both"):
            self.qualify(ci_run(1), ci_run(2, event="workflow_dispatch"),
                         jobs={1: [ci_job("unit")], 2: [ci_job("fixture")]})

    def test_only_main_pushes_and_dispatches_of_apple_main_count(self):
        for event in ("push", "workflow_dispatch"):
            with self.subTest(event=event):
                self.assertEqual(self.qualify(ci_run(1, event=event))[0]["id"], 1)
        for change in ({"event": "pull_request"}, {"event": "pull_request_target"}, {"head_branch": "x"},
                       {"path": release.IOS_WORKFLOW},
                       {"event": "workflow_dispatch", "head_branch": "x"},
                       {"event": "workflow_dispatch", "path": ".github/workflows/ci.yml"}):
            with self.subTest(change), self.assertRaisesRegex(release.ReleaseError, "no iOS CI run"):
                self.qualify(ci_run(1, **change))

    def test_a_cancelled_pair_is_passed_over_and_an_unfinished_one_is_not(self):
        cancelled = [ci_job("unit"), ci_job("fixture", conclusion="cancelled")]
        run, _ = self.qualify(ci_run(1), ci_run(2, conclusion="cancelled"), jobs={2: cancelled})
        self.assertEqual(run["id"], 1)
        queued = [ci_job("unit"), ci_job("fixture", status="queued", conclusion=None)]
        with self.assertRaisesRegex(release.ReleaseError, "not finished"):
            self.qualify(ci_run(1), ci_run(2, status="in_progress", conclusion=None), jobs={2: queued})
        # A run waiting on another Apple suite doesn't hold up completed iOS jobs.
        self.assertEqual(self.qualify(ci_run(1, status="in_progress", conclusion=None))[1],
                         {"unit": SHA, "fixture": SHA})

    def test_the_commit_must_be_a_full_sha(self):
        for sha in ("main", "a" * 39, "--help"):
            for command in (release.gate, release.require_head):
                with self.assertRaisesRegex(release.ReleaseError, "full lowercase SHA"):
                    command(sha)

    def test_only_the_head_of_main_ships(self):
        def remote(sha):
            return mock.patch.object(release, "run", return_value=mock.Mock(stdout=f"{sha}\trefs/heads/main\n"))

        with remote("a" * 40):
            release.require_head("a" * 40)
        for command in (release.gate, release.require_head):
            with remote("b" * 40), self.assertRaisesRegex(release.ReleaseError, "main is now"):
                command("a" * 40)

    def test_gate_reads_paginated_jobs_and_checks_each_source_and_the_trigger_recipe(self):
        with tempfile.TemporaryDirectory() as directory:
            git = git_at(directory)
            tested = git_commit(git, {"ios/App.swift": "initial", release.WORKFLOW: "workflow"}, "Initial iOS app")
            unrelated = git_commit(git, {"README.md": "unrelated"}, "Docs")
            changed = git_commit(git, {"ios/App.swift": "new"}, "Change the app")
            workflow_changed = git_commit(git, {release.WORKFLOW: "new workflow"}, "Change the workflow")
            current = unrelated
            runs = [ci_run(1, event="workflow_dispatch", head_sha=tested)]
            jobs = {1: [ci_job("unit", tested), ci_job("fixture", tested, conclusion="failure"),
                        ci_job("fixture", unrelated, run_attempt=2)]}

            def api(command, **_):
                if command[:2] == ["git", "ls-remote"]:
                    return mock.Mock(stdout=f"{current}\trefs/heads/main\n")
                self.assertEqual(command[:6], ["gh", "api", "--hostname", "github.com", "--paginate", "--slurp"])
                endpoint = command[6]
                if endpoint.endswith("/workflows/apple-main.yml/runs?branch=main&per_page=100"):
                    return mock.Mock(stdout=json.dumps([{"workflow_runs": [run]} for run in runs]))
                match = re.search(r"/runs/(\d+)/jobs\?filter=all&per_page=100$", endpoint)
                self.assertIsNotNone(match)
                return mock.Mock(stdout=json.dumps([{"jobs": [job]} for job in jobs[int(match[1])]]))

            with mock.patch.object(release, "ROOT", Path(directory)), mock.patch.object(release, "run", api), \
                    mock.patch("builtins.print") as output:
                release.gate(current)
                output.assert_called_once_with(f"iOS CI run 1 (unit at {tested}; fixture at {unrelated}) covers {current}")

                current = changed
                jobs[1].append(ci_job("fixture", changed, run_attempt=3))
                with self.assertRaisesRegex(release.ReleaseError, "no result for both"):
                    release.gate(current)

                current = workflow_changed
                runs[0] = ci_run(1, head_sha=changed)
                jobs[1] = ci_pair(current)
                with self.assertRaisesRegex(release.ReleaseError, "no iOS CI run"):
                    release.gate(current)

                # A late push can test the new tree with the old recipe. Only the current dispatch qualifies.
                later = "2026-12-15T00:00:09Z"
                runs[0] |= {"updated_at": later}
                jobs[1][1]["completed_at"] = later
                runs.append(ci_run(2, event="workflow_dispatch", head_sha=current))
                jobs[2] = ci_pair(current)
                output.reset_mock()
                release.gate(current)
                output.assert_called_once_with(f"iOS CI run 2 (unit at {current}; fixture at {current}) covers {current}")
                with mock.patch("scripts.apple_ci_impact.compare", return_value=mock.Mock(complete=False, suites=set())), \
                        self.assertRaisesRegex(release.ReleaseError, "no iOS CI run"):
                    release.gate(current)


class VersionTests(unittest.TestCase):
    def test_a_later_minute_gives_a_higher_single_integer(self):
        start = datetime.datetime(2026, 12, 31, 23, 59, tzinfo=datetime.timezone.utc)
        first, second = (release.build_number(start + datetime.timedelta(minutes=n)) for n in (0, 1))
        self.assertEqual(first, "202612312359")
        self.assertLess(int(first), int(second))

    def info(self, **changes):
        return {
            "CFBundleIdentifier": release.BUNDLE_ID, "CFBundleShortVersionString": "0.1.0",
            "CFBundleVersion": "202612010000", "ITSAppUsesNonExemptEncryption": False,
            "DTSDKName": "iphoneos26.5",
        } | changes

    def test_info_plist_must_match_the_build(self):
        self.assertEqual(release.info_problems(self.info(), "202612010000", "0.1.0"), [])
        for change in (
            {"CFBundleVersion": "1"}, {"CFBundleShortVersionString": "1.0"}, {"DTSDKName": "iphoneos18.5"},
            {"DTSDKName": None}, {"ITSAppUsesNonExemptEncryption": None}, {"CFBundleIdentifier": "other"},
        ):
            with self.subTest(change):
                self.assertEqual(len(release.info_problems(self.info(**change), "202612010000", "0.1.0")), 1)

    def test_project_takes_both_versions_from_build_settings(self):
        project = (release.PROJECT / "project.yml").read_text()
        self.assertIn("CFBundleShortVersionString: $(MARKETING_VERSION)", project)
        self.assertIn("CFBundleVersion: $(CURRENT_PROJECT_VERSION)", project)


class PrivacyTests(unittest.TestCase):
    MANIFEST = plistlib.loads((release.PROJECT / "Sources/PrivacyInfo.xcprivacy").read_bytes())

    def test_declared_use_passes_and_undeclared_use_does_not(self):
        used = release.used_categories({"_OBJC_CLASS_$_NSUserDefaults"}, set())
        self.assertEqual(release.privacy_problems(self.MANIFEST, used), [])
        self.assertEqual(release.privacy_problems(self.MANIFEST, release.used_categories({"_fstat"}, set())), [])
        for symbol in ("_mach_absolute_time", "_statfs"):
            used = release.used_categories({symbol}, set())
            self.assertEqual(len(release.privacy_problems(self.MANIFEST, used)), 1)

    # Transcribed from Apple's NSPrivacyAccessedAPIType page (read 2026-11-30), each API by the
    # name it has in a binary. Deliberately not derived from the script's tables.
    APPLE_SYMBOLS = {
        "FileTimestamp": """
            _NSFileCreationDate _NSFileModificationDate _NSURLContentModificationDateKey _NSURLCreationDateKey
            _getattrlist _getattrlistbulk _fgetattrlist _stat _fstat _fstatat _lstat _getattrlistat""",
        "SystemBootTime": "_mach_absolute_time",
        "DiskSpace": """
            _NSURLVolumeAvailableCapacityKey _NSURLVolumeAvailableCapacityForImportantUsageKey
            _NSURLVolumeAvailableCapacityForOpportunisticUsageKey _NSURLVolumeTotalCapacityKey
            _NSFileSystemFreeSize _NSFileSystemSize
            _statfs _statvfs _fstatfs _fstatvfs _getattrlist _fgetattrlist _getattrlistat""",
        "UserDefaults": "_OBJC_CLASS_$_NSUserDefaults",
    }
    APPLE_SELECTORS = {
        "FileTimestamp": "fileModificationDate",
        "SystemBootTime": "systemUptime",
        "ActiveKeyboards": "activeInputModes",
    }

    def test_every_api_apple_lists_is_recognized_in_each_of_its_categories(self):
        for table, as_arguments in (
            (self.APPLE_SYMBOLS, lambda name: ({name}, set())),
            (self.APPLE_SELECTORS, lambda name: (set(), {name})),
        ):
            names = {name for listed in table.values() for name in listed.split()}
            for name in names:
                expected = {f"NSPrivacyAccessedAPICategory{c}" for c, listed in table.items() if name in listed.split()}
                with self.subTest(name):
                    self.assertEqual(release.used_categories(*as_arguments(name)), expected)

    def test_selectors_are_whole_names_including_the_first_in_the_section(self):
        output = ("app:\nContents of (__TEXT,__objc_methname) section\n"
                  "0000000100004000  systemUptime\n000000010000400d  systemUptimeLabel\n")
        self.assertEqual(release.selectors(output), {"systemUptime", "systemUptimeLabel"})
        self.assertFalse(release.used_categories(set(), {"systemUptimeLabel"}))

    def test_a_category_without_a_reason_is_undeclared(self):
        category = "NSPrivacyAccessedAPICategoryUserDefaults"
        manifest = {"NSPrivacyAccessedAPITypes": [
            {"NSPrivacyAccessedAPIType": category, "NSPrivacyAccessedAPITypeReasons": []}]}
        self.assertEqual(len(release.privacy_problems(manifest, {category})), 1)

    def test_debug_code_is_found_and_still_exists_to_find(self):
        self.assertEqual(release.debug_problems(b"release"), [])
        sources = b"".join(path.read_bytes() for path in (release.PROJECT / "Sources").rglob("*.swift"))
        self.assertEqual(len(release.debug_problems(sources)), len(release.DEBUG_MARKERS))


def binary(file_type=2, commands=(), cpu=0x0100000C):
    body = b"".join(commands)
    return struct.pack("<8I", 0xFEEDFACF, cpu, 0, file_type, len(commands), len(body), 0, 0) + body


def segment(*sections):
    body = b"".join(name.encode().ljust(16, b"\0") + b"\0" * 64 for name in sections)
    return struct.pack("<2I", 0x19, 72 + len(body)) + b"\0" * 56 + struct.pack("<2I", len(sections), 0) + body


SIGNATURE = struct.pack("<4I", 0x1D, 16, 0, 0)
NUMBER = "202612010000"


def make_archive(directory):
    """What an unsigned archive of this app holds."""
    archive = directory / "PhoenixMobile.xcarchive"
    app = release.archived_app(archive)
    app.mkdir(parents=True)
    (archive / "Info.plist").write_bytes(plistlib.dumps({"ApplicationProperties": {
        "ApplicationPath": "Applications/PhoenixMobile.app", "CFBundleIdentifier": release.BUNDLE_ID,
        "CFBundleVersion": NUMBER}}))
    (app / "Info.plist").write_bytes(plistlib.dumps({
        "CFBundleIdentifier": release.BUNDLE_ID, "CFBundleExecutable": "PhoenixMobile", "CFBundleVersion": NUMBER}))
    (app / "PhoenixMobile").write_bytes(binary(commands=[segment("__text", "__objc_methname")]))
    (app / "Assets.car").write_bytes(b"BOMStore")
    dwarf = archive / "dSYMs/PhoenixMobile.app.dSYM/Contents/Resources/DWARF"
    dwarf.mkdir(parents=True)
    (dwarf / "PhoenixMobile").write_bytes(binary(file_type=10))
    return archive


def in_app(name, content=b"x"):
    def spoil(archive):
        path = release.archived_app(archive) / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)
    return spoil


def in_archive(name, content=b"x"):
    def spoil(archive):
        path = archive / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)
    return spoil


def link(name, target):
    return lambda archive: (archive / name).symlink_to(target)


def edited(name, change):
    def spoil(archive):
        path = archive / name
        info = plistlib.loads(path.read_bytes())
        change(info)
        path.write_bytes(plistlib.dumps(info))
    return spoil


def link_archive(archive):
    moved = archive.with_name("real")
    archive.rename(moved)
    archive.symlink_to(moved)


APP_INFO = "Products/Applications/PhoenixMobile.app/Info.plist"
HOSTILE = {
    "a symlinked archive": link_archive,
    "an absolute symlink": link("Products/Applications/PhoenixMobile.app/x", "/etc/passwd"),
    "a relative symlink": link("Products/Applications/PhoenixMobile.app/x", "Info.plist"),
    "a symlink in the dSYMs": link("dSYMs/PhoenixMobile.app.dSYM/x", "/etc"),
    "a dangling symlink": link("x", "nowhere"),
    "a pipe": lambda archive: os.mkfifo(release.archived_app(archive) / "pipe"),
    "another top-level folder": in_archive("SwiftSupport/x"),
    "a second app": in_archive("Products/Applications/Other.app/x"),
    "another product": in_archive("Products/Library/x"),
    "another dSYM": in_archive("dSYMs/Other.dSYM/x"),
    "code among the dSYMs": in_archive("dSYMs/PhoenixMobile.app.dSYM/x", binary()),
    "an ApplicationPath to another app": edited("Info.plist", lambda info: info["ApplicationProperties"].update(
        ApplicationPath="Applications/Other.app")),
    "another bundle ID": edited("Info.plist", lambda info: info["ApplicationProperties"].update(
        CFBundleIdentifier="com.example")),
    "no ApplicationProperties": edited("Info.plist", dict.clear),
    "an app with another bundle ID": edited(APP_INFO, lambda info: info.update(CFBundleIdentifier="com.example")),
    "an app with another executable": edited(APP_INFO, lambda info: info.update(CFBundleExecutable="Other")),
    "a malformed Info.plist": in_archive("Info.plist", b"<"),
    "no executable": lambda archive: (release.archived_app(archive) / "PhoenixMobile").unlink(),
    "an app extension": in_app("PlugIns/Evil.appex/Evil"),
    "an extension folder": in_app("Extensions/x"),
    "a watch app": in_app("Watch/x"),
    "a framework": in_app("Frameworks/x"),
    "a folder in another case": in_app("plugins/x"),
    "a nested bundle elsewhere": in_app("a/b/Evil.appex/x"),
    "a dynamic library": in_app("evil.dylib"),
    "a second Mach-O": in_app("data.bin", binary()),
    "a fat Mach-O": in_app("data.bin", bytes.fromhex("cafebabe00000002")),
    "a static library": in_app("data.bin", b"!<arch>\n"),
    "entitlements": in_app("archived-expanded-entitlements.xcent"),
    "a provisioning profile": in_app("embedded.mobileprovision"),
    "a signature": in_app("_CodeSignature/CodeResources"),
    "a signed executable": in_app("PhoenixMobile", binary(commands=[SIGNATURE])),
    "entitlements in the executable": in_app("PhoenixMobile", binary(commands=[segment("__entitlements")])),
    "DER entitlements in the executable": in_app("PhoenixMobile", binary(commands=[segment("__ents_der")])),
    "a library as the executable": in_app("PhoenixMobile", binary(file_type=6)),
    "an x86 executable": in_app("PhoenixMobile", binary(cpu=0x01000007)),
    "a fat executable": in_app("PhoenixMobile", bytes.fromhex("cafebabe") + b"\0" * 64),
    "entitlements behind a NUL in the section name": in_app(
        "PhoenixMobile", binary(commands=[segment("__entitlements\0x")])),
    "wrapped bitcode": in_app("data.bin", bytes.fromhex("dec0170b") + b"\0" * 16),
    "raw bitcode": in_app("data.bin", bytes.fromhex("4243c0de") + b"\0" * 16),
    "a nested Info.plist": in_app("folder/Info.plist"),
    "a platform Info.plist": in_app("Info-iphoneos.plist"),
    "a device Info.plist": in_app("Info~ipad.plist"),
    "a platform bundle ID": edited(APP_INFO, lambda info: info.update({"CFBundleIdentifier-iphoneos": "com.example"})),
    "a device bundle ID": edited(APP_INFO, lambda info: info.update({"CFBundleIdentifier~ipad": "com.example"})),
    "a platform executable": edited(APP_INFO, lambda info: info.update({"CFBundleExecutable-iphoneos": "Other"})),
    "a truncated executable": in_app("PhoenixMobile", binary(commands=[SIGNATURE])[:34]),
    "an endless load command": in_app("PhoenixMobile", binary(commands=[struct.pack("<2I", 1, 0)])),
}


class ArchiveTests(unittest.TestCase):
    def problems(self, spoil=lambda archive: None):
        with tempfile.TemporaryDirectory() as directory:
            archive = make_archive(Path(directory))
            spoil(archive)
            return release.archive_problems(archive, NUMBER)

    def test_the_app_s_own_archive_is_accepted(self):
        self.assertEqual(self.problems(), [])

    def test_every_hostile_archive_is_refused(self):
        for name, spoil in HOSTILE.items():
            with self.subTest(name):
                self.assertTrue(self.problems(spoil))

    def test_a_symlinked_path_is_not_resolved_away(self):
        with mock.patch.object(release, "ship") as ship, tempfile.TemporaryDirectory() as directory:
            archive = make_archive(Path(directory))
            link_archive(archive)
            release.main(["validate", str(archive)])
            self.assertEqual(ship.call_args.args[0].name, "PhoenixMobile.xcarchive")

    def test_building_checks_the_real_archive(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "PhoenixMobile.xcarchive"
            with mock.patch.object(release, "run"), mock.patch.object(release, "xcodebuild"), \
                    mock.patch.object(release, "check_app"), \
                    mock.patch.object(release, "check_archive") as check, mock.patch("builtins.print"):
                release.archive(path)
            self.assertEqual(check.call_args.args[0], path)


class SigningTests(unittest.TestCase):
    ENTITLEMENTS = {
        "application-identifier": f"{TEAM}.{release.BUNDLE_ID}", "com.apple.developer.team-identifier": TEAM,
        "get-task-allow": False, "beta-reports-active": True,
    }
    DETAILS = (f"Authority=Apple Distribution: Someone ({TEAM})\nAuthority=Apple Root CA\n"
               f"TeamIdentifier={TEAM}\n")

    def test_credentials_are_whole_or_absent(self):
        self.assertEqual(release.credentials({"APPLE_TEAM_ID": TEAM}), (TEAM, None))
        environment = {"APPLE_TEAM_ID": TEAM} | KEY
        self.assertEqual(release.credentials(environment), (TEAM, list(KEY.values())))
        self.assertFalse(set(KEY) & set(environment))
        for name in KEY:
            with self.subTest(name), self.assertRaises(release.ReleaseError):
                release.credentials({"APPLE_TEAM_ID": TEAM} | KEY | {name: ""})
        with self.assertRaises(release.ReleaseError):
            release.credentials(KEY)

    def test_the_hosted_route_never_falls_back_to_an_account(self):
        with self.assertRaisesRegex(release.ReleaseError, "missing from this environment"):
            release.credentials({"APPLE_TEAM_ID": TEAM, "GITHUB_ACTIONS": "true"})

    def test_uploads_are_internal_only_and_keep_our_build_number(self):
        options = release.export_options(TEAM, "upload")
        self.assertIs(options["testFlightInternalTestingOnly"], True)
        self.assertIs(options["manageAppVersionAndBuildNumber"], False)

    def test_the_key_is_private_and_gone_after_the_export(self):
        modes = []

        def run(command, **_):
            self.assertNotIn("key contents", " ".join(command))
            key = Path(command[command.index("-authenticationKeyPath") + 1])
            self.assertEqual(key.read_text(), "key contents\n")
            modes.append(stat.S_IMODE(key.stat().st_mode))
            if len(modes) == 2:
                raise release.ReleaseError("export failed")

        with tempfile.TemporaryDirectory() as directory, mock.patch.object(release, "xcodebuild", run):
            arguments = (Path("a.xcarchive"), TEAM, list(KEY.values()), "export", Path(directory))
            release.export(*arguments)
            self.assertFalse((Path(directory) / "key.p8").exists())
            with self.assertRaises(release.ReleaseError):
                release.export(*arguments)
            self.assertFalse((Path(directory) / "key.p8").exists())
        self.assertEqual(modes, [0o600, 0o600])

    def ship(self, upload, spoil=lambda archive: None, payload=("Payload/PhoenixMobile.app/x",), leftovers=False):
        with tempfile.TemporaryDirectory() as directory:
            archive = make_archive(Path(directory))
            spoil(archive)
            destinations = []

            def export(path, team, key, destination, work):
                destinations.append(destination)
                (work / destination).mkdir()
                with release.zipfile.ZipFile(work / destination / "app.ipa", "w") as package:
                    for name in payload:
                        package.writestr(name, "x")
                return work / destination

            def unkeyed(result):
                def call(*_, **__):
                    self.assertFalse(set(KEY) & set(os.environ))
                    return result
                return call

            signature = mock.Mock(stdout=plistlib.dumps(self.ENTITLEMENTS), stderr=self.DETAILS)
            with mock.patch.dict(os.environ, {"APPLE_TEAM_ID": TEAM, "RUNNER_TEMP": directory} | KEY), \
                    mock.patch.object(release, "export", export), \
                    mock.patch.object(release, "check_app", unkeyed(None)), \
                    mock.patch.object(release, "run", unkeyed(signature)), \
                    mock.patch("builtins.print"):
                try:
                    release.ship(archive, upload)
                except release.ReleaseError:
                    return destinations, False
            if not leftovers:
                names = sorted(path.name for path in Path(directory).iterdir())
                self.assertEqual(names, ["PhoenixMobile.xcarchive"])
            return destinations, True

    def test_a_refused_archive_never_reaches_the_export(self):
        for name, spoil in HOSTILE.items():
            with self.subTest(name):
                self.assertEqual(self.ship(upload=True, spoil=spoil), ([], False))

    def test_an_exported_app_with_more_in_it_is_not_uploaded(self):
        for extra in ("Payload/PhoenixMobile.app/PlugIns/Evil.appex/Evil", "Payload/Other.app/x"):
            with self.subTest(extra):
                payload = ("Payload/PhoenixMobile.app/x", extra)
                self.assertEqual(self.ship(upload=True, payload=payload), (["export"], False))

    def test_extended_attributes_are_cleared_after_the_archive_is_checked(self):
        events = []
        with mock.patch.object(release, "check_archive", lambda *_: events.append("checked")):
            def run(command, **_):
                events.append(command[:2])
                raise release.ReleaseError("far enough")

            with tempfile.TemporaryDirectory() as directory, mock.patch.object(release, "run", run), \
                    mock.patch.dict(os.environ, {"APPLE_TEAM_ID": TEAM} | KEY), \
                    self.assertRaises(release.ReleaseError):
                release.ship(make_archive(Path(directory)), False)
        self.assertEqual(events, ["checked", ["/usr/bin/xattr", "-cr"]])

    def test_a_cleanup_that_fails_does_not_undo_an_upload(self):
        def broken(*_, ignore_errors=False, **__):
            if not ignore_errors:
                raise OSError("busy")

        with mock.patch.object(release, "shutil", mock.Mock(rmtree=broken)):
            destinations, shipped = self.ship(upload=True, leftovers=True)
        self.assertEqual((destinations, shipped), (["export", "upload"], True))

    def test_validate_never_uploads(self):
        self.assertEqual(self.ship(upload=False), (["export"], True))

    def test_upload_checks_an_export_first(self):
        self.assertEqual(self.ship(upload=True), (["export", "upload"], True))

    def test_a_development_signature_is_refused(self):
        good = self.ENTITLEMENTS
        self.assertEqual(release.signature_problems(good, self.DETAILS, TEAM), [])
        for name in good:
            missing = {key: value for key, value in good.items() if key != name}
            with self.subTest(name):
                self.assertEqual(len(release.signature_problems(missing, self.DETAILS, TEAM)), 1)
        self.assertTrue(release.signature_problems(good | {"get-task-allow": True}, self.DETAILS, TEAM))
        for extra in ("keychain-access-groups", "com.apple.security.application-groups"):
            self.assertEqual(len(release.signature_problems(good | {extra: ["x"]}, self.DETAILS, TEAM)), 1)
        self.assertTrue(release.signature_problems(good | {"beta-reports-active": 1}, self.DETAILS, TEAM))
        for details in (
            self.DETAILS.replace("Apple Distribution", "Apple Development"),
            self.DETAILS.replace(f"TeamIdentifier={TEAM}", "TeamIdentifier=OTHER12345"),
            "Authority=Apple Root CA\n" + self.DETAILS,
            "",
        ):
            with self.subTest(details):
                self.assertTrue(release.signature_problems(good, details, TEAM))


class XcodebuildTests(unittest.TestCase):
    FAILURE = [
        "note: starting", 'Created bundle at path "/var/folders/x/T/Phoenix Mobile_1.xcdistributionlogs".',
        "error: exportArchive Copy failed", "error: exportArchive Copy failed", "** EXPORT FAILED **",
    ]

    def run_fake(self, script):
        """Runs xcodebuild() with a real process that stands in for it."""
        real, seen = release.subprocess.Popen, {}

        def popen(command, **options):
            seen.update(command=command, env=options["env"])
            return real(["/bin/sh", "-c", script], **options)

        with mock.patch.object(release.subprocess, "Popen", popen), mock.patch("builtins.print") as shown:
            release.xcodebuild(["-exportArchive", "-authenticationKeyID", "KEYID12345"])
        return seen, shown

    def test_only_the_system_s_tools_are_in_its_path(self):
        with mock.patch.dict(os.environ, {"PATH": "/opt/local/bin:/usr/bin", "DEVELOPER_DIR": "/x"}):
            seen, _ = self.run_fake('test "$PATH" = /usr/bin:/bin:/usr/sbin:/sbin')
        self.assertEqual(seen["command"][0], "/usr/bin/xcodebuild")
        self.assertEqual(seen["env"]["PATH"], "/usr/bin:/bin:/usr/sbin:/sbin")
        self.assertEqual(seen["env"]["DEVELOPER_DIR"], "/x")

    def test_a_failure_shows_its_errors_and_not_the_command(self):
        with self.assertRaises(release.ReleaseError) as raised:
            self.run_fake("echo 'error: exportArchive Copy failed'; exit 70")
        self.assertIn("Copy failed", str(raised.exception))
        self.assertNotIn("KEYID12345", str(raised.exception))

    def test_output_is_shown_as_it_comes(self):
        _, shown = self.run_fake("echo one; echo two >&2")
        self.assertEqual([call.args[0] for call in shown.call_args_list], ["one\n", "two\n"])

    def test_the_failure_names_each_error_once_and_the_log(self):
        self.assertEqual(release.xcodebuild_failure("-exportArchive", self.FAILURE).splitlines(), [
            "xcodebuild -exportArchive failed:",
            "  error: exportArchive Copy failed",
            "logs: /var/folders/x/T/Phoenix Mobile_1.xcdistributionlogs",
        ])

    def test_without_an_error_line_the_last_lines_are_shown(self):
        self.assertIn("  line 9", release.xcodebuild_failure("archive", [f"line {n}" for n in range(10)]))

    def test_the_command_line_block_is_not_shown(self):
        lines = ["Command line invocation:", "    /usr/bin/xcodebuild -authenticationKeyID KEYID12345", "", "stopped"]
        message = release.xcodebuild_failure("archive", lines)
        self.assertNotIn("KEYID12345", message)
        self.assertIn("stopped", message)

    def test_a_process_left_holding_the_pipe_does_not_hang_it(self):
        with mock.patch.object(release, "READ_AFTER_EXIT", 0.2):
            start = time.monotonic()
            self.run_fake("sleep 60 & echo $! >&2; exit 0")
        self.assertLess(time.monotonic() - start, 30)

    def test_output_that_cannot_be_shown_fails_the_run_without_hanging_it(self):
        def broken(*_, **__):
            raise BrokenPipeError("closed")

        # More than a pipe holds, so a reader that stopped would hang the command.
        command = ["/bin/sh", "-c", "i=0; while [ $i -lt 4000 ]; do echo 0123456789012345678901234567890123456789; i=$((i+1)); done"]
        with self.assertRaisesRegex(release.ReleaseError, "could not be shown: closed"):
            release.supervise(command, broken)

    def test_a_group_that_is_already_gone_does_not_hide_why_we_stopped(self):
        for gone in (ProcessLookupError, PermissionError):
            real, calls = release.subprocess.Popen.wait, []

            def wait(process, timeout=None):
                calls.append(timeout)
                if len(calls) == 1:
                    raise SystemExit(143)
                return real(process, timeout)

            with self.subTest(gone), mock.patch.object(release.subprocess.Popen, "wait", wait), \
                    mock.patch.object(release.os, "killpg", side_effect=gone), self.assertRaises(SystemExit):
                release.supervise(["/bin/sh", "-c", "exit 0"])

    def test_a_step_outlasts_the_command_it_stops(self):
        default = release.supervise.__defaults__[1]
        self.assertGreater(release.STEP_GRACE, 2 * default)

    def test_being_stopped_stops_the_whole_group(self):
        with tempfile.TemporaryDirectory() as directory:
            pid_file = Path(directory) / "pid"

            def stopped(*_):
                while not pid_file.exists() or not pid_file.read_text().strip():
                    time.sleep(0.01)
                raise SystemExit(143)

            real = release.subprocess.Popen.wait
            calls = []

            def wait(process, timeout=None):
                calls.append(timeout)
                return stopped() if len(calls) == 1 else real(process, timeout)

            with mock.patch.object(release.subprocess.Popen, "wait", wait), self.assertRaises(SystemExit):
                release.supervise(["/bin/sh", "-c", f"sleep 600 & echo $! > {pid_file}; wait"])
            child = int(pid_file.read_text())
            for _ in range(500):
                try:
                    os.kill(child, 0)
                except ProcessLookupError:
                    break
                time.sleep(0.01)
            else:
                self.fail("the grandchild is still running")

    def test_a_missing_account_says_to_open_xcode(self):
        for line in ("error: exportArchive No Accounts", "missing Xcode-Token"):
            self.assertIn("Open Xcode > Settings > Accounts, even if", release.xcodebuild_failure("-exportArchive", [line]))
        self.assertNotIn("Open Xcode", release.xcodebuild_failure("-exportArchive", self.FAILURE))


class LocalTests(unittest.TestCase):
    SHA = "a" * 40

    def local(self, mode="upload", team=TEAM, fails=(), cleanup_fails=False, environment=None):
        """Runs local() on a stand-in for git and the steps, and says what happened."""
        events = []

        def happen(name):
            events.append(name)
            if name in fails:
                raise release.ReleaseError(f"{name} failed")

        def supervise(command, env, grace, **_):
            self.assertEqual(grace, release.STEP_GRACE)
            step = command[3]
            self.assertEqual(Path(command[2]).parts[-3:], ("source", "scripts", "ios_release.py"))
            events.append((step, sorted(set(KEY) & set(env)), "CARGO_TARGET_DIR" in env))
            if step == "archive" and step not in fails:
                Path(command[4]).mkdir()
            return 1 if step in fails else 0

        def git_output(*arguments):
            if arguments[0] == "rev-parse":
                return self.SHA + "\n"
            happen("worktree")
            self.assertEqual(arguments[-1], self.SHA)
            self.assertIn("--detach", arguments)
            Path(arguments[-2]).mkdir()
            return ""

        with tempfile.TemporaryDirectory() as directory, \
                mock.patch.dict(os.environ, {"APPLE_TEAM_ID": team, "CARGO_TARGET_DIR": "/shared"} | KEY), \
                mock.patch.object(release, "RELEASES", Path(directory)), \
                mock.patch.object(release, "git_output", git_output), \
                mock.patch.object(release, "gate", lambda sha: happen("gate")), \
                mock.patch.object(release, "require_head", lambda sha: happen("head")), \
                mock.patch.object(release, "supervise", supervise), \
                mock.patch.object(release.subprocess, "run", lambda *_, **__: mock.Mock(returncode=1)), \
                mock.patch("builtins.print"):
            error = None
            try:
                release.local(mode)
            except release.ReleaseError as raised:
                error = str(raised)
            kept = sorted(path.name for build in Path(directory).iterdir() for path in build.iterdir())
        return events, error, kept

    ALL_KEYS = sorted(KEY)

    def test_it_gates_tests_archives_checks_the_head_and_ships_the_checkout(self):
        for mode in ("upload", "validate"):
            events, error, kept = self.local(mode)
            self.assertEqual(events, [
                "gate", "worktree", ("test", [], False), ("archive", [], False), "head", (mode, self.ALL_KEYS, False)])
            self.assertIsNone(error)
            self.assertEqual(kept, ["PhoenixMobile.xcarchive"])

    def test_it_refuses_before_building(self):
        for arguments in ({"mode": "archive"}, {"team": ""}, {"fails": ("gate",)}):
            with self.subTest(arguments):
                events, error, kept = self.local(**arguments)
                self.assertTrue(error)
                self.assertNotIn("worktree", events)
                self.assertEqual(kept, [])

    def test_failing_tests_stop_before_the_archive_and_leave_nothing(self):
        events, error, kept = self.local(fails=("test",))
        self.assertEqual(events[-1], ("test", [], False))
        self.assertIn("test failed", error)
        self.assertEqual(kept, [])

    def test_a_main_that_moved_during_the_tests_is_not_shipped(self):
        events, error, kept = self.local(fails=("head",))
        self.assertEqual(events[-1], "head")
        self.assertNotIn("ios_release.py upload", error)
        self.assertEqual(kept, ["PhoenixMobile.xcarchive"])

    def test_a_failed_upload_keeps_the_archive_and_says_how_to_go_on(self):
        _, error, kept = self.local(fails=("upload",))
        self.assertEqual(kept, ["PhoenixMobile.xcarchive"])
        self.assertRegex(error, rf"APPLE_TEAM_ID={TEAM} python3 scripts/ios_release.py upload \S+/PhoenixMobile.xcarchive")

    def test_removing_the_checkout_leaves_every_other_record(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve() / "repo"
            identity = ["-c", "user.name=t", "-c", "user.email=t@t", "-c", "core.hooksPath=/dev/null"]

            def git(*arguments, cwd=root):
                return release.subprocess.run(
                    ["git", *identity, *arguments], cwd=cwd, check=True, capture_output=True, text=True).stdout

            root.mkdir()
            git("init", "-q")
            git("commit", "-q", "--allow-empty", "-m", "x")
            for name in ("missing", "present", "source"):
                git("worktree", "add", "-q", "--detach", str(root.parent / name))
            missing = root.parent / "missing"
            (missing / "staged").write_text("only in the index")
            git("add", "staged", cwd=missing)
            missing.rename(root.parent / "elsewhere")
            with mock.patch.object(release, "ROOT", root):
                release.remove_checkout(root.parent / "source")
            self.assertEqual(sorted(p.name for p in (root / ".git/worktrees").iterdir()), ["missing", "present"])
            (root.parent / "elsewhere").rename(missing)
            self.assertIn("A  staged", git("status", "--porcelain", cwd=missing))

    def test_nothing_prunes_worktrees(self):
        source = (ROOT / "scripts/ios_release.py").read_text()
        self.assertNotIn('"prune"', source)

    def test_a_real_new_checkout_has_no_ignored_or_edited_files(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "source"
            sha = release.git_output("rev-parse", "HEAD").strip()
            release.git_output("-c", "core.hooksPath=/dev/null", "worktree", "add", "--detach", str(source), sha)
            try:
                state = release.subprocess.run(
                    ["git", "status", "--porcelain", "--ignored"], cwd=source, capture_output=True, text=True)
                self.assertEqual(state.stdout, "")
            finally:
                release.git_output("worktree", "remove", "--force", str(source))

    RUNTIMES = {"runtimes": [
        {"identifier": f"iOS-{version}", "name": f"iOS {version}", "version": version, "isAvailable": available,
         "platform": platform, "supportedDeviceTypes": [
             {"name": name, "identifier": name} for name in ("iPhone 9", "iPhone 16 Pro", "iPad", "iPhone 16", "iPhone Air", "iPhone 11")]}
        for version, available, platform in (
            ("9.3", True, "iOS"), ("18.4", True, "iOS"), ("26.5", False, "iOS"), ("27.0", True, "watchOS"))]}

    def run_tests(self, fail=None):
        calls = []

        def run(command, **_):
            calls.append(command[2])
            return mock.Mock(stdout={
                "list": json.dumps(self.RUNTIMES), "iphonesimulator": "18.4\n"}.get(command[2], "UDID\n"))

        def xcodebuild(arguments, **_):
            scheme = arguments[arguments.index("-scheme") + 1]
            self.assertIn("platform=iOS Simulator,id=UDID", arguments)
            calls.append(scheme)
            if scheme == fail:
                raise release.ReleaseError("xcodebuild test failed")

        with mock.patch.object(release, "run", run), mock.patch.object(release, "xcodebuild", xcodebuild), \
                mock.patch.object(release, "generate"), \
                mock.patch.object(release.subprocess, "run", lambda command, **_: calls.append(command[2:])):
            try:
                release.test(Path("dd"))
            except release.ReleaseError:
                calls.append("failed")
        return calls

    def test_both_schemes_run_on_a_simulator_of_their_own(self):
        cleanup = [["shutdown", "UDID"], ["delete", "UDID"]]
        self.assertEqual(
            self.run_tests(), ["iphonesimulator", "list", "create", "PhoenixMobile", "PhoenixMobileFixtures", *cleanup])
        self.assertEqual(
            self.run_tests(fail="PhoenixMobile"), ["iphonesimulator", "list", "create", "PhoenixMobile", *cleanup, "failed"])
        self.assertEqual(self.run_tests(fail="PhoenixMobileFixtures")[-1], "failed")

    def test_the_simulator_is_the_one_of_xcode_s_sdk(self):
        self.assertEqual(release.simulator_runtime(self.RUNTIMES, "18.4"), ("iOS-18.4", "iPhone 16 Pro"))
        for sdk in ("26.5", "27.0", "18.5"):  # not available, another platform, not installed
            with self.assertRaisesRegex(release.ReleaseError, f"iOS {sdk} simulator is not installed"):
                release.simulator_runtime(self.RUNTIMES, sdk)

    def test_notes_take_a_commit_and_only_what_ci_covers(self):
        for since in ("--output=x", "main", "HEAD~1"):
            with self.assertRaises(release.ReleaseError):
                release.notes(since)
        with tempfile.TemporaryDirectory() as directory:
            git = git_at(directory)
            since = git_commit(git, {"ios/App.swift": "old"}, "Initial app")
            git_commit(git, {"README.md": "new"}, "Docs")
            git_commit(git, {"ios/App.swift": "new"}, "feat(ios): x")
            with mock.patch.object(release, "ROOT", Path(directory)):
                self.assertEqual(release.notes(since), "feat(ios): x")
                self.assertEqual(release.notes(git("rev-parse", "HEAD")), "No app changes.")


class FixtureWorkflowTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        checkout = self.root / "git"
        checkout.mkdir()
        self.git = git_at(checkout)
        self.checkout = checkout
        self.ui = "ios/PhoenixMobile/UITests"
        self.shared = f"{self.ui}/PhoenixMobileFixtureUITests.swift"
        self.first = f"{self.ui}/First.swift"
        self.second = f"{self.ui}/Second.swift"
        skip_script = "scripts/ios_capture_skips.sh"
        self.initial = git_commit(self.git, {
            self.shared: "// Shared fixture code\n", self.first: "func testCaptureFirst() {}\n",
            self.second: "func testCaptureSecond() {}\n", skip_script: (ROOT / skip_script).read_text(),
        }, "Initial fixture tests")
        self.git("switch", "-c", "pr")
        git_commit(self.git, {self.first: "// PR edit\nfunc testCaptureFirst() {}\n"}, "Edit first capture")
        self.source = git_commit(self.git, {"README.md": "unrelated"}, "Unrelated PR commit")

        step = IOS_WORKFLOW.split("- name: Test no-server fixture scheme\n", 1)[1].split("\n      - name:", 1)[0]
        self.shell = textwrap.dedent(step.split("\n        run: |\n", 1)[1]).replace("${{ steps.sim.outputs.device }}", "device")
        fake_xcodebuild = self.root / "xcodebuild"
        fake_xcodebuild.write_text("#!/bin/bash\nprintf '%s\\n' \"$@\"\n")
        fake_xcodebuild.chmod(0o755)

    def captures_skipped(self, base, source=None):
        result = subprocess.run(
            ["bash", "-c", self.shell], cwd=self.checkout / "ios/PhoenixMobile", check=True, capture_output=True, text=True,
            env={**os.environ, "PATH": f"{self.root}:{os.environ['PATH']}", "GITHUB_WORKSPACE": str(self.checkout),
                 "RUNNER_TEMP": str(self.root), "BASE": base, "SOURCE": source or self.source},
        )
        return [line.rsplit("/", 1)[-1] for line in result.stdout.splitlines() if line.startswith("-skip-testing:")]

    def test_changed_fixture_file_is_selected_from_pr_merge_base_not_tip(self):
        self.git("switch", "main")
        base = git_commit(self.git, {self.second: "// Main edit\nfunc testCaptureSecond() {}\n"}, "Edit second capture")
        self.git("switch", "pr")
        self.assertEqual(self.captures_skipped(base), ["testCaptureSecond"])

    def test_no_base_or_no_complete_diff_runs_every_capture(self):
        for base in ("", OTHER_SHA, "main", "--help"):
            with self.subTest(base=base):
                self.assertEqual(self.captures_skipped(base), [])
        source = git_commit(self.git, {"line\nbreak": "path with ambiguous line representation"}, "Add odd path")
        self.assertEqual(self.captures_skipped(self.initial, source), [])

    def test_moving_a_shared_input_out_of_its_old_path_runs_every_capture(self):
        self.git("mv", self.shared, "README-fixtures.md")
        source = git_commit(self.git, {}, "Move shared fixture file")
        self.assertEqual(self.captures_skipped(self.initial, source), [])

    def test_iOS_jobs_name_and_checkout_the_same_source(self):
        main = (ROOT / release.WORKFLOW).read_text()
        main_suite = (ROOT / release.MAIN_SUITE_WORKFLOW).read_text()
        outer = re.search(r"\n  validate:\n    name: (.*)\n", main)[1].replace("${{ matrix.suite }}", "ios")
        caller = re.search(r"\n  ios:\n    name: (.*)\n", main_suite)[1]
        caller = caller.replace("${{ inputs.suite }}", "ios").replace("${{ needs.source.outputs.sha }}", SHA)
        name = re.search(r"^    name: (.*)$", IOS_WORKFLOW, re.M)[1]
        for suite in ("unit", "fixture"):
            rendered = name.replace("${{ matrix.suite }}", suite).replace("${{ inputs.source }}", SHA)
            match = release.IOS_JOB.fullmatch(f"{outer} / {caller} / {rendered}")
            self.assertIsNotNone(match)
            self.assertEqual(match.groupdict(), {"suite": suite, "source": SHA})
        self.assertIn("ref: ${{ inputs.source }}\n", IOS_WORKFLOW)
        self.assertIn("persist-credentials: false\n", IOS_WORKFLOW)


class WorkflowTests(unittest.TestCase):
    def test_it_only_runs_by_hand(self):
        triggers = WORKFLOW.split("\non:\n")[1].split("\npermissions:")[0]
        self.assertEqual(re.findall(r"^  (\w+):", triggers, re.M), ["workflow_dispatch"])

    def test_validate_is_the_default(self):
        self.assertIn("default: validate\n", WORKFLOW)

    def test_actions_are_pinned_to_commits(self):
        uses = re.findall(r"uses: (\S+)", WORKFLOW)
        self.assertTrue(uses)
        for action in uses:
            self.assertRegex(action, r"^actions/(checkout|upload-artifact|download-artifact)@[0-9a-f]{40}$")

    def test_the_archive_s_name_and_digest_come_from_the_build_that_made_it(self):
        build, ship = WORKFLOW.split("\n  ship:\n")
        self.assertIn('artifact=unsigned-archive-$ATTEMPT"', build)
        self.assertIn("ATTEMPT: ${{ github.run_attempt }}", build)
        self.assertIn("name: ${{ needs.build.outputs.artifact }}", ship)
        self.assertIn("DIGEST: ${{ needs.build.outputs.digest }}", ship)
        self.assertNotIn("run_attempt", ship)

    def test_secrets_appear_in_one_step_of_the_protected_job(self):
        before, ship = WORKFLOW.split("\n  ship:\n")
        self.assertNotIn("secrets.", before)
        self.assertNotIn("environment:", before)
        self.assertIn("needs: [gate, build]\n", ship)
        for build_code in ("brew", "rustup", "cargo", "xcodegen", " archive "):
            self.assertNotIn(build_code, ship)
        self.assertIn("environment: ios-testflight\n", ship)
        steps = re.split(r"\n      - ", ship)
        with_secrets = [step for step in steps if "secrets." in step]
        self.assertEqual(len(with_secrets), 1)
        order = ["ios_release.py head", "download-artifact", "shasum -a 256 -c", "tar -xzf", "secrets."]
        self.assertEqual([ship.index(text) for text in order], sorted(ship.index(text) for text in order))
        self.assertEqual(ship.count("python3 -I scripts/"), ship.count("python3 "))
        self.assertIn("if: always()\n        run: rm -rf \"$RUNNER_TEMP/signing\"", steps[-1])


if __name__ == "__main__":
    unittest.main()
