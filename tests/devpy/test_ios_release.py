import datetime
import importlib.util
import plistlib
import re
import stat
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("ios_release", ROOT / "scripts/ios_release.py")
release = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(release)
WORKFLOW = (ROOT / ".github/workflows/ios-testflight.yml").read_text()
TEAM = "ABCDE12345"
KEY = {
    "APP_STORE_CONNECT_KEY_ID": "KEYID12345",
    "APP_STORE_CONNECT_ISSUER_ID": "00000000-0000-0000-0000-000000000000",
    "APP_STORE_CONNECT_API_KEY": "key contents",
}


def ci_run(number, **changes):
    return {
        "id": number, "run_number": number, "path": release.WORKFLOW, "event": "push",
        "head_branch": "main", "head_sha": "a" * 40, "status": "completed", "conclusion": "success",
    } | changes


class GateTests(unittest.TestCase):
    def qualify(self, *runs, same=lambda sha: sha == "a" * 40):
        return release.qualifying_run(list(runs), same)

    def test_newest_run_of_the_same_sources_decides(self):
        self.assertEqual(self.qualify(ci_run(1), ci_run(3), ci_run(2, conclusion="failure"))["id"], 3)
        with self.assertRaisesRegex(release.ReleaseError, "run 2 .*did not pass"):
            self.qualify(ci_run(1), ci_run(2, conclusion="failure"))

    def test_runs_of_other_sources_do_not_count(self):
        self.assertEqual(self.qualify(ci_run(1), ci_run(2, head_sha="b" * 40, conclusion="failure"))["id"], 1)
        with self.assertRaisesRegex(release.ReleaseError, "no iOS CI run"):
            self.qualify(ci_run(1, head_sha="b" * 40))

    def test_only_main_pushes_of_the_ios_workflow_count(self):
        for change in ({"event": "pull_request"}, {"head_branch": "x"}, {"path": ".github/workflows/ci.yml"}):
            with self.subTest(change), self.assertRaisesRegex(release.ReleaseError, "no iOS CI run"):
                self.qualify(ci_run(1, **change))

    def test_a_cancelled_run_is_passed_over_and_an_unfinished_one_is_not(self):
        self.assertEqual(self.qualify(ci_run(1), ci_run(2, conclusion="cancelled"))["id"], 1)
        with self.assertRaisesRegex(release.ReleaseError, "not finished"):
            self.qualify(ci_run(1), ci_run(2, status="in_progress", conclusion=None))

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

    def test_paths_come_from_the_push_filter(self):
        text = 'on:\n  pull_request:\n    paths:\n      - "no"\n  push:\n    branches:\n      - main\n    paths:\n      - "ios/**"\n      - "Cargo.lock"\n\njobs:\n  a:\n    - "no"\n'
        self.assertEqual(release.ci_paths(text), ["ios/**", "Cargo.lock"])
        with self.assertRaises(release.ReleaseError):
            release.ci_paths("on:\n  push:\n    branches:\n      - main\n")

    def test_a_filter_it_does_not_understand_is_refused(self):
        for item in ('      - "!ios/x"', "      - 'ios/**'", "      - ios/**", '      - "a?"', '      - "a" # c',
                     '    paths-ignore:', '    paths: ["ios/**"]'):
            text = 'on:\n  push:\n    branches:\n      - main\n    paths:\n      - "ios/**"\n' + item + "\n"
            with self.subTest(item), self.assertRaisesRegex(release.ReleaseError, "does not understand"):
                release.ci_paths(text)

    def test_the_real_ios_workflow_covers_the_app_and_this_script(self):
        paths = release.ci_paths((ROOT / release.WORKFLOW).read_text())
        self.assertLessEqual({"ios/**", "scripts/ios_release.py"}, set(paths))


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


class SigningTests(unittest.TestCase):
    ENTITLEMENTS = {
        "application-identifier": f"{TEAM}.{release.BUNDLE_ID}", "com.apple.developer.team-identifier": TEAM,
        "get-task-allow": False, "beta-reports-active": True,
    }
    DETAILS = (f"Authority=Apple Distribution: Someone ({TEAM})\nAuthority=Apple Root CA\n"
               f"TeamIdentifier={TEAM}\n")

    def test_credentials_are_whole_or_absent(self):
        self.assertEqual(release.credentials({"APPLE_TEAM_ID": TEAM}), (TEAM, None))
        self.assertEqual(release.credentials({"APPLE_TEAM_ID": TEAM} | KEY), (TEAM, list(KEY.values())))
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

    def test_the_key_is_private_and_reaches_xcodebuild_only_as_a_file(self):
        calls = []
        with tempfile.TemporaryDirectory() as directory, \
                mock.patch.dict(release.os.environ, KEY), \
                mock.patch.object(release, "run", lambda command, **options: calls.append((command, options))):
            release.export(Path("a.xcarchive"), TEAM, list(KEY.values()), "export", Path(directory))
            mode = (Path(directory) / "key.p8").stat().st_mode
        self.assertEqual(stat.S_IMODE(mode), 0o600)
        command, options = calls[0]
        self.assertNotIn("key contents", " ".join(command))
        self.assertFalse(set(KEY) & set(options["env"]))

    def ship(self, upload):
        with tempfile.TemporaryDirectory() as directory:
            archive = Path(directory) / "a.xcarchive"
            release.archived_app(archive).mkdir(parents=True)
            (release.archived_app(archive) / "Info.plist").write_bytes(plistlib.dumps({"CFBundleVersion": "202612010000"}))
            destinations = []

            def export(path, team, key, destination, work):
                destinations.append(destination)
                (work / destination).mkdir()
                with release.zipfile.ZipFile(work / destination / "app.ipa", "w") as package:
                    package.writestr("Payload/PhoenixMobile.app/x", "x")
                return work / destination

            with mock.patch.dict(release.os.environ, {"APPLE_TEAM_ID": TEAM, "RUNNER_TEMP": directory} | KEY), \
                    mock.patch.object(release, "export", export), \
                    mock.patch.object(release, "check_app"), \
                    mock.patch.object(release, "run", return_value=mock.Mock(
                        stdout=plistlib.dumps(self.ENTITLEMENTS), stderr=self.DETAILS)):
                release.ship(archive, upload)
            self.assertEqual(sorted(path.name for path in Path(directory).iterdir()), ["a.xcarchive"])
            return destinations

    def test_validate_never_uploads(self):
        self.assertEqual(self.ship(upload=False), ["export"])

    def test_upload_checks_an_export_first(self):
        self.assertEqual(self.ship(upload=True), ["export", "upload"])

    def test_a_development_signature_is_refused(self):
        good = self.ENTITLEMENTS
        self.assertEqual(release.signature_problems(good, self.DETAILS, TEAM), [])
        for name in good:
            missing = {key: value for key, value in good.items() if key != name}
            with self.subTest(name):
                self.assertEqual(len(release.signature_problems(missing, self.DETAILS, TEAM)), 1)
        self.assertTrue(release.signature_problems(good | {"get-task-allow": True}, self.DETAILS, TEAM))
        self.assertTrue(release.signature_problems(good | {"beta-reports-active": 1}, self.DETAILS, TEAM))
        for details in (
            self.DETAILS.replace("Apple Distribution", "Apple Development"),
            self.DETAILS.replace(f"TeamIdentifier={TEAM}", "TeamIdentifier=OTHER12345"),
            "Authority=Apple Root CA\n" + self.DETAILS,
            "",
        ):
            with self.subTest(details):
                self.assertTrue(release.signature_problems(good, details, TEAM))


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
