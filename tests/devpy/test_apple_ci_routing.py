"""Deterministic offline tests for the optional private Bash status route."""
from collections import deque
from contextlib import redirect_stdout
import io
import json
import pathlib
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import apple_ci_main as main

SOURCE = "a" * 40
PIN = "b" * 40
BEFORE = "c" * 40
REPO = "repos/scottopell/phoenix-ide"
REF = "refs/heads/main"
ACTIVITY_PATH = REPO + "/activity?ref=refs%2Fheads%2Fmain&direction=desc&per_page=2"
REF_PATH = REPO + "/git/ref/heads/main"
REPOSITORY = {"id": 1152151096}
CONTEXT = f"Private Mac CI / phoenix-main @ {PIN}"
SCOTT = {"id": 996472, "login": "scottopell"}
FOREIGN = {"id": 1, "login": "scottopell"}
MERGE = {"id": 73, "before": BEFORE, "after": SOURCE, "ref": REF, "activity_type": "pr_merge",
         "actor": SCOTT, "timestamp": "2026-12-24T10:00:00Z"}
OLDER = dict(MERGE, id=72, after=BEFORE, timestamp="2026-12-24T09:59:59Z")
SUCCESS = {"id": 901, "context": CONTEXT, "creator": SCOTT, "state": "success",
           "description": "Private suite passed (activity 73)", "created_at": "2026-12-24T10:00:03Z"}
PENDING = dict(SUCCESS, id=900, state="pending", description="Waiting for private suite",
               created_at="2026-12-24T10:00:01Z")
FAILURE = dict(SUCCESS, id=902, state="failure", created_at="2026-12-24T10:00:04Z")
LIVE_REF = {"ref": REF, "object": {"type": "commit", "sha": SOURCE}}


def status_pages(*pages, combined=False):
    endpoint = "status" if combined else "statuses"
    return [(f"{REPO}/commits/{SOURCE}/{endpoint}?per_page=100&page={number}", page)
            for number, page in enumerate(pages, 1)]


def combined_page(*rows, **changes):
    # A real combined status response does not include the creator. The overall
    # state also does not tell us whether the exact private context passed.
    return dict({"sha": SOURCE, "total_count": len(rows), "state": "failure",
                 "statuses": [{k: v for k, v in row.items() if k != "creator"} for row in rows]}, **changes)


def poll(*pages, activity=(MERGE, OLDER)):
    return [(REPO, REPOSITORY), (ACTIVITY_PATH, list(activity)), *status_pages(*pages)]


def confirm(*pages, combined=None):
    return status_pages(combined_page(SUCCESS) if combined is None else combined, combined=True) + final_checks() + status_pages(*pages)


def final_checks(live_ref=LIVE_REF):
    return [(REPO, REPOSITORY), (ACTIVITY_PATH, [MERGE, OLDER]), (REF_PATH, live_ref)]


def unrelated(start):
    return [{"id": i, "context": f"unrelated/{i}"} for i in range(start, start + 100)]


class RoutingTests(unittest.TestCase):
    def setUp(self):
        self.api = self.enterContext(patch.object(main, "gh"))
        self.gitrun = self.enterContext(patch.object(main.subprocess, "run"))
        self.clock = self.enterContext(patch.object(main, "time"))
        self.now = 0
        self.clock.monotonic.side_effect = lambda: self.now
        self.clock.time.side_effect = lambda: main._instant(SUCCESS["created_at"]).timestamp() + self.now
        self.clock.sleep.side_effect = AssertionError("unexpected poll")
        self.gitrun.side_effect = AssertionError("unexpected Git operation")

    def fake_fetch(self, sha=SOURCE):
        self.gitrun.side_effect = [Mock(stdout=""), Mock(stdout=sha + "\n")]

    def allow_poll(self):
        def sleep(duration):
            self.now += duration
        self.clock.sleep.side_effect = sleep

    def route(self, replies, before=BEFORE, *, pin=PIN):
        remaining = deque(replies)
        self.api.reset_mock()

        def get(*args, timeout):
            self.assertTrue(remaining, f"unexpected API call: {args}")
            path, payload = remaining.popleft()
            self.assertEqual(args[:4], ("api", "--method", "GET", path))
            self.assertEqual(args[4:], ("-H", "Cache-Control: no-cache", "-H", "Pragma: no-cache",
                                        "-H", "X-GitHub-Api-Version: 2022-11-28"))
            self.assertGreater(timeout, 0)
            self.assertLessEqual(timeout, 30)
            if isinstance(payload, Exception):
                raise payload
            return json.dumps(payload)

        self.api.side_effect = get
        with patch.object(main, "REVIEWED_CONTROL_PIN", pin):
            result = main.private_route(SOURCE, before)
        self.assertFalse(remaining, f"missing calls: {[path for path, _ in remaining]}")
        return result

    def test_only_literal_pin_enables_private_route(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            path = root / main.BASH_CONTROL_PIN_PATH
            path.parent.mkdir()
            for content in (None, b"", b"\n", b"a" * 39, b"A" * 40, b"a" * 41,
                            b"a" * 40 + b"\r\n", b"a" * 40 + b"\n\n",
                            b"a" * 40 + b" ", b"a" * 40 + b"\ncomment",
                            b'PIN="' + b"a" * 40 + b'"', b"\xff" * 40):
                with self.subTest(content=content):
                    if content is not None:
                        path.write_bytes(content)
                    pin = main.read_control_pin(root)
                    self.assertEqual(pin, "")
                    with patch.object(main, "REVIEWED_CONTROL_PIN", pin):
                        self.assertEqual(main.private_route(SOURCE, BEFORE), "hosted")
                        with self.assertRaises(SystemExit):
                            main.cli(["report", "bash-launch", SOURCE, "1", "private"])
            for suffix in (b"", b"\n"):
                path.write_bytes(PIN.encode() + suffix)
                self.assertEqual(main.read_control_pin(root), PIN)
            path.chmod(0o755)
            self.assertEqual(main.read_control_pin(root), "")
            path.rename(root / "target")
            path.symlink_to(root / "target")
            (root / "target").chmod(0o644)
            self.assertEqual(main.read_control_pin(root), "")
            path.unlink()
            path.mkdir()
            self.assertEqual(main.read_control_pin(root), "")
        self.api.assert_not_called()
        self.gitrun.assert_not_called()

    def test_rotated_file_uses_only_its_reviewed_context(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            path = root / main.BASH_CONTROL_PIN_PATH
            path.parent.mkdir()
            path.write_text(PIN + "\n", encoding="ascii")
            pin = main.read_control_pin(root)
        self.fake_fetch()
        with patch.object(main, "REVIEWED_CONTROL_PIN", pin):
            self.assertEqual(main.private_context(), CONTEXT)
        self.assertEqual(self.route(poll([SUCCESS]) + confirm([SUCCESS]), pin=pin), "private")

    def test_invalid_pin_and_bad_push_do_not_read_github(self):
        with patch.object(main, "REVIEWED_CONTROL_PIN", "invalid"), redirect_stdout(io.StringIO()) as output:
            main.cli(["route-private", "bash-launch", SOURCE, BEFORE])
        self.assertEqual(output.getvalue(), "route=hosted\n")
        with patch.object(main, "REVIEWED_CONTROL_PIN", PIN):
            for source in ("", None, SOURCE[:12], SOURCE + "x"):
                self.assertEqual(main.private_route(source, BEFORE), "hosted")
        for before in (None, "", BEFORE[:12], SOURCE):
            with self.subTest(before=before):
                self.assertEqual(self.route([], before=before), "hosted")
        self.api.assert_not_called()
        self.gitrun.assert_not_called()

    def test_changed_or_missing_bash_recipe_runs_hosted_without_polling(self):
        with patch.object(main, "REVIEWED_BASH_RECIPE", "0" * 64):
            self.assertEqual(self.route([]), "hosted")
        with patch.object(pathlib.Path, "read_bytes", side_effect=FileNotFoundError):
            self.assertEqual(self.route([]), "hosted")
        self.api.assert_not_called()

    def test_exact_success_rechecks_latest_status_and_current_main_before_private(self):
        self.fake_fetch()
        self.assertEqual(self.route(poll([SUCCESS, PENDING]) + confirm([SUCCESS, PENDING])),
                         "private")
        self.assertEqual([call.args[0] for call in self.gitrun.call_args_list],
                         [["git", "fetch", "--no-tags", "origin", REF], ["git", "rev-parse", "FETCH_HEAD"]])
        self.clock.sleep.assert_not_called()

    def test_missing_or_ineligible_activity_stops_before_polling(self):
        self.assertEqual(self.route([(REPO, {"id": 7})]), "hosted")
        for activity in ([], [None], [dict(MERGE, after=PIN)], [dict(MERGE, activity_type="push")],
                         [dict(MERGE, ref="refs/heads/other")], [dict(MERGE, actor=FOREIGN)],
                         [dict(MERGE, before=PIN)], [dict(MERGE, timestamp="yesterday")],
                         [dict(MERGE, id="73")], [dict(MERGE, id=0)], [dict(MERGE, id=-73)],
                         [dict(MERGE, id=True)], [MERGE, dict(OLDER, timestamp=MERGE["timestamp"])],
                         [MERGE, dict(OLDER, timestamp=SUCCESS["created_at"])]):
            with self.subTest(activity=activity):
                self.assertEqual(self.route(poll(activity=activity)), "hosted")
        self.clock.sleep.assert_not_called()

    def test_bad_latest_status_never_defers_to_an_older_success(self):
        for status in (
            *[dict(SUCCESS, id=value) for value in (0, -1, True, "901", None)],
            dict(FAILURE, description="Private suite passed"),
            dict(FAILURE, state="error"), FAILURE,
            dict(FAILURE, state="success", description="Private suite passed (activity 72)"),
            dict(FAILURE, state="success", description="Private suite passed (activity 073)"),
            dict(FAILURE, state="success", description="Private suite passed (activity 73) extra"),
            dict(FAILURE, state="success", creator=FOREIGN),
            dict(FAILURE, context=CONTEXT.lower()),
        ):
            with self.subTest(status=status):
                self.assertEqual(self.route(poll([status, SUCCESS])), "hosted")
        for created_at in ("2026-12-24T09:59:59Z", MERGE["timestamp"]):
            self.assertEqual(self.route(poll([dict(SUCCESS, created_at=created_at)])), "hosted")
        self.clock.sleep.assert_not_called()

    def test_latest_timestamp_must_be_unambiguous_even_on_a_later_page(self):
        first_page = [SUCCESS, *unrelated(1000)[:99]]
        for timestamp in (SUCCESS["created_at"], "2026-12-24T10:00:03.000Z", FAILURE["created_at"]):
            with self.subTest(timestamp=timestamp):
                self.assertEqual(self.route(poll(first_page, [dict(FAILURE, created_at=timestamp)])), "hosted")
        self.assertEqual(self.route(poll([SUCCESS, dict(PENDING, created_at=SUCCESS["created_at"])])), "hosted")
        self.assertEqual(self.route(poll(first_page, [SUCCESS])), "hosted")

    def test_combined_must_confirm_exact_sha_and_status(self):
        for payload in (
            combined_page(SUCCESS, sha=PIN), combined_page(), combined_page(SUCCESS, total_count=2),
            combined_page(SUCCESS, total_count=True), combined_page(SUCCESS, dict(SUCCESS, id=902)),
            combined_page(dict(SUCCESS, id=0)), combined_page(dict(SUCCESS, id=902)),
            combined_page(dict(SUCCESS, state="failure")), combined_page(dict(SUCCESS, description="changed")),
            combined_page(dict(SUCCESS, created_at=FAILURE["created_at"])), combined_page(dict(SUCCESS, context=CONTEXT.lower())),
        ):
            with self.subTest(payload=payload):
                self.assertEqual(self.route(poll([SUCCESS]) + status_pages(payload, combined=True)), "hosted")

    def test_second_individual_read_rejects_changed_or_unowned_status(self):
        for fresh in ([], [FAILURE, SUCCESS], [dict(SUCCESS, id=902)], [dict(SUCCESS, creator=FOREIGN)],
                      [dict(SUCCESS, created_at=FAILURE["created_at"])],
                      [SUCCESS, dict(FAILURE, created_at=SUCCESS["created_at"])],
                      [dict(PENDING, id=902, created_at=FAILURE["created_at"]), SUCCESS]):
            with self.subTest(fresh=fresh):
                self.fake_fetch()
                self.assertEqual(self.route(poll([SUCCESS]) + confirm(fresh)), "hosted")

    def test_replacement_during_fetch_forces_hosted(self):
        def fetch(*args, **kwargs):
            # Only the initial history read may have happened before fetch.
            reads = [call for call in self.api.call_args_list if "/statuses?" in call.args[3]]
            self.assertEqual(len(reads), 1)
            return Mock(stdout=SOURCE + "\n")

        self.gitrun.side_effect = fetch
        self.assertEqual(self.route(poll([SUCCESS]) + confirm([FAILURE, SUCCESS])), "hosted")
        self.assertEqual(self.gitrun.call_count, 2)

    def test_pagination_works_in_all_three_status_reads(self):
        first = unrelated(1000)
        self.fake_fetch()
        initial = poll(first, [SUCCESS, PENDING])
        combined = status_pages(combined_page(*first, total_count=101),
                                combined_page(SUCCESS, total_count=101), combined=True)
        self.assertEqual(self.route(initial + combined + final_checks() + status_pages(first, [SUCCESS])),
                         "private")

    def test_bounded_or_malformed_pagination_fails_closed(self):
        pages = [unrelated(1000 + 100 * i) for i in range(main.STATUS_PAGE_LIMIT)]
        for replies in (poll(*pages),
                        poll([SUCCESS]) + status_pages(*[combined_page(*p, total_count=501) for p in pages], combined=True),
                        poll([SUCCESS]) + confirm(*pages), poll([None]), poll([{"id": 901}]),
                        poll([SUCCESS]) + status_pages(combined_page(*pages[0], total_count=101),
                                                       combined_page(SUCCESS, total_count=102), combined=True)):
            with self.subTest(paths=[path for path, _ in replies]):
                self.fake_fetch()
                self.assertEqual(self.route(replies), "hosted")

    def test_final_repository_activity_rest_and_git_ref_must_match(self):
        proof = poll([SUCCESS]) + status_pages(combined_page(SUCCESS), combined=True)
        self.assertEqual(self.route(proof + [(REPO, {"id": 7})]), "hosted")
        for activity in ([dict(MERGE, id=74)], [dict(MERGE, ref="refs/heads/other")], [MERGE, dict(OLDER, timestamp=MERGE["timestamp"])]):
            self.assertEqual(self.route(proof + [(REPO, REPOSITORY), (ACTIVITY_PATH, activity)]), "hosted")
        for ref in (dict(LIVE_REF, ref="refs/tags/main"), dict(LIVE_REF, object={"sha": SOURCE, "type": "tag"}),
                    dict(LIVE_REF, object={"sha": PIN, "type": "commit"}), {"object": LIVE_REF["object"]}):
            self.assertEqual(self.route(proof + final_checks(ref)), "hosted")
        self.gitrun.assert_not_called()
        self.fake_fetch(PIN)
        self.assertEqual(self.route(proof + final_checks()), "hosted")
        self.gitrun.side_effect = subprocess.TimeoutExpired("git", 30)
        self.assertEqual(self.route(proof + final_checks()), "hosted")

    def test_pending_and_absence_poll_without_confirmation_or_ref_reads(self):
        self.allow_poll()
        self.fake_fetch()
        running = dict(PENDING, description="Private suite running (run 106)")
        self.assertEqual(self.route(poll([]) + poll([PENDING]) + poll([running])
                                    + poll([SUCCESS]) + confirm([SUCCESS])), "private")
        self.assertEqual([call.args for call in self.clock.sleep.call_args_list], [(90,), (90,), (90,)])

    def test_only_the_same_freshly_seen_pending_row_can_age_in_place(self):
        self.now = 300
        self.assertEqual(self.route(poll([PENDING])), "hosted")
        self.assertEqual(self.route(poll([dict(SUCCESS, created_at="2026-12-24T11:00:00Z")])), "hosted")
        self.clock.sleep.assert_not_called()
        self.allow_poll()
        self.now = 0
        self.assertEqual(self.route(poll([PENDING]) * 4 + poll([dict(PENDING, id=905)])), "hosted")
        self.assertEqual(self.now, 360)
        self.now = 0
        self.assertEqual(self.route(poll([PENDING]) + poll([])), "hosted")
        self.assertEqual(self.now, 90)

    def test_stale_or_foreign_pending_does_not_poll(self):
        for changes in ({"created_at": "2026-12-24T09:59:59Z"}, {"created_at": MERGE["timestamp"]},
                        {"creator": FOREIGN}, {"id": 0}, {"description": "Checking"},
                        {"description": "Private suite running (run 0)"}, {"description": PENDING["description"] + " extra"}):
            with self.subTest(changes=changes):
                self.assertEqual(self.route(poll([dict(PENDING, **changes)])), "hosted")
        self.clock.sleep.assert_not_called()

    def test_absence_grace_and_pending_budget_are_bounded(self):
        self.allow_poll()
        self.assertEqual(self.route(poll([]) * 4), "hosted")
        self.assertEqual(self.now, main.INITIAL_ABSENCE_GRACE)
        self.now = 0
        self.clock.sleep.reset_mock()
        with patch.object(main, "ROUTE_BUDGET", 180):
            self.assertEqual(self.route(poll([PENDING]) * 2), "hosted")
        self.clock.sleep.assert_called_once_with(main.POLL_SECONDS)
        self.gitrun.assert_not_called()

    def test_api_error_or_timeout_fails_closed(self):
        for error in (OSError("offline"), subprocess.TimeoutExpired("gh", 30),
                      subprocess.CalledProcessError(1, "gh")):
            with self.subTest(error=error):
                self.assertEqual(self.route(poll(error)), "hosted")
                self.assertEqual(self.route(poll([SUCCESS]) + status_pages(error, combined=True)), "hosted")
                self.fake_fetch()
                self.assertEqual(self.route(poll([SUCCESS]) + confirm(error)), "hosted")


if __name__ == "__main__":
    unittest.main()
