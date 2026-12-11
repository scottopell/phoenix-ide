"""scripts/ios_capture_skips.sh: which iOS capture tests a pull request skips.

Each case runs the script, under the strict mode it sets itself, against a temporary tree.
"""

import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/ios_capture_skips.sh"
WORKFLOW = (ROOT / ".github/workflows/ios.yml").read_text()
SKIP = "-skip-testing:PhoenixMobileFixtureUITests/PhoenixMobileFixtureUITests/"
UI = "ios/PhoenixMobile/UITests"
WATCHED = "ios/PhoenixMobile/Sources/Views/Markdown/MarkdownLinkMenu.swift"


class CaptureSkipTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.write(f"{UI}/PhoenixMobileFixtureUITests.swift", "func testShared() {}\n")
        self.write(f"{UI}/PhoenixMobileFixtureUITests+Markdown.swift",
                   "    func testMarkdownCapturesInEachAppearance() {}\n")
        self.write(f"{UI}/PhoenixMobileFixtureUITests+LinkMenu.swift",
                   f"// Runs on a pull request when it changes: {WATCHED}\n"
                   "    func testATableCellsLinkHasItsLinkMenu() {}\n"
                   "    func testCaptureTheSystemsLinkMenuIsTheCellsLinkMenu() {}\n")
        self.write(WATCHED, "enum MarkdownLinkMenu {}\n")

    def tearDown(self):
        self.tmp.cleanup()

    def write(self, path, text):
        file = self.root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text)

    def run_script(self, *changed):
        args = ["bash", str(SCRIPT), str(self.root)]
        if changed is not None and changed != (None,):
            listing = self.root / "changed.txt"
            listing.write_text("".join(f"{path}\n" for path in changed))
            args.append(str(listing))
        return subprocess.run(args, capture_output=True, text=True)

    def skipped(self, result):
        self.assertEqual(result.returncode, 0, result.stderr)
        return sorted(line.removeprefix(SKIP) for line in result.stdout.splitlines())

    ALL = ["testCaptureTheSystemsLinkMenuIsTheCellsLinkMenu", "testMarkdownCapturesInEachAppearance"]

    def test_an_unrelated_change_skips_every_capture_test(self):
        result = self.run_script("ios/PhoenixMobile/Sources/Views/ToolViews.swift")
        self.assertEqual(self.skipped(result), self.ALL)

    def test_a_capture_tests_own_file_runs_only_its_tests(self):
        result = self.run_script(f"{UI}/PhoenixMobileFixtureUITests+Markdown.swift")
        self.assertEqual(self.skipped(result), ["testCaptureTheSystemsLinkMenuIsTheCellsLinkMenu"])
        self.assertIn("running testMarkdownCapturesInEachAppearance", result.stderr)

    def test_a_watched_path_runs_its_test(self):
        result = self.run_script(WATCHED)
        self.assertEqual(self.skipped(result), ["testMarkdownCapturesInEachAppearance"])
        self.assertIn(f"{WATCHED} changed", result.stderr)

    def test_a_shared_path_runs_every_capture_test(self):
        for shared in [f"{UI}/PhoenixMobileFixtureUITests.swift", ".github/workflows/ios.yml"]:
            with self.subTest(shared=shared):
                self.assertEqual(self.skipped(self.run_script(shared, "ios/PhoenixMobile/Sources/Views/ToolViews.swift")), [])

    def test_main_skips_nothing(self):
        self.assertEqual(self.skipped(subprocess.run(["bash", str(SCRIPT), str(self.root)], capture_output=True, text=True)), [])

    def test_a_watched_path_that_does_not_exist_fails(self):
        (self.root / WATCHED).unlink()
        for changed in [(), ("ios/PhoenixMobile/Sources/Views/ToolViews.swift",)]:
            with self.subTest(changed=changed):
                args = ["bash", str(SCRIPT), str(self.root)]
                if changed:
                    listing = self.root / "changed.txt"
                    listing.write_text("".join(f"{p}\n" for p in changed))
                    args.append(str(listing))
                result = subprocess.run(args, capture_output=True, text=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(f"watches {WATCHED}, which does not exist", result.stderr)

    def test_no_capture_tests_fails(self):
        for file in (self.root / UI).glob("*.swift"):
            file.write_text("func testSomethingElse() {}\n")
        result = self.run_script("ios/PhoenixMobile/Sources/Views/ToolViews.swift")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no capture tests found", result.stderr)

    def test_the_fixture_step_takes_its_skips_from_the_script(self):
        self.assertIn("scripts/ios_capture_skips.sh", WORKFLOW)


if __name__ == "__main__":
    unittest.main()
