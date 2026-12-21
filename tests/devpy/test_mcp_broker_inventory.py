import importlib.util
import io
import json
import socket
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

SCRIPT = Path(__file__).parents[2] / "scripts/examples/mcp_broker_inventory.py"
SPEC = importlib.util.spec_from_file_location("mcp_broker_inventory", SCRIPT)
inventory = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(inventory)

START = "2030-01-01T00:00:00Z"
END = "2030-01-02T00:00:00Z"
WINDOW = {"start": START, "end": END}
PATH = "/private-fixture/broker.sock"
KEY = "1a" * 32
TOOL = {"name": "list_events", "input_schema": {"type": "object"}, "schema_revision": "schema-1"}
DISCOVERY = {"v": 1, "ok": True, "source_revision": "source-1", "tools": [TOOL]}
LOCAL_CHECK = {"v": 1, "ok": True, "status": "locally_eligible"}


def event(event_id, start="2030-01-01T09:00:00Z", end="2030-01-01T10:00:00Z"):
    return {"id": event_id, "start": start, "end": end}


def page(events=(), cursor=None):
    return {"v": 1, "ok": True, "data": {"events": list(events), "next_cursor": cursor}}


class Clock:
    now = 100.0

    def __call__(self):
        return self.now


class FakeSocket:
    def __init__(self, clock, reply, *, delay=0, chunk_size=8192):
        self.clock = clock
        self.reply = reply if isinstance(reply, bytes) else json.dumps(reply).encode() + b"\n"
        self.delay = delay
        self.chunk_size = chunk_size
        self.timeouts = []
        self.closed = False

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.closed = True

    def settimeout(self, timeout):
        self.timeouts.append(timeout)

    def connect(self, path):
        self.path = path

    def sendall(self, request):
        assert request.endswith(b"\n") and request.count(b"\n") == 1
        self.request = json.loads(request)

    def recv(self, size):
        self.clock.now += self.delay
        self.delay = 0
        size = min(size, self.chunk_size)
        chunk, self.reply = self.reply[:size], self.reply[size:]
        return chunk


class InventoryTest(unittest.TestCase):
    def setUp(self):
        self.clock = Clock()

    def run_scan(self, *connections, start=START, end=END):
        with patch.object(inventory.socket, "socket", side_effect=connections) as factory:
            result = inventory.acquire(PATH, KEY, start, end, clock=self.clock)
        self.assertEqual(factory.call_count, len(connections))
        for call in factory.call_args_list:
            self.assertEqual(call.args, (socket.AF_UNIX, socket.SOCK_STREAM))
        for connection in connections:
            self.assertTrue(connection.closed)
            self.assertEqual(connection.path, PATH)
            self.assertGreater(min(connection.timeouts), 0)
            self.assertLessEqual(max(connection.timeouts), 4)
        return result

    def assert_incomplete(self, result, page, reason, **details):
        self.assertEqual(result, {"status": "incomplete", "window": WINDOW, "page": page,
                                  "reason": reason, **details})

    def run_cache_check(self, connection):
        deadline = self.clock() + 4

        def remaining():
            seconds = deadline - self.clock()
            if seconds <= 0:
                raise inventory.Incomplete("deadline_exceeded")
            return seconds

        with patch.object(inventory.socket, "socket", side_effect=(connection,)) as factory:
            try:
                inventory.check_cached_source(PATH, KEY, server="demo-calendar", tool="list_events",
                                              source_revision="source-1", remaining=remaining)
            finally:
                factory.assert_called_once_with(socket.AF_UNIX, socket.SOCK_STREAM)
                self.assertTrue(connection.closed)
                self.assertEqual(connection.path, PATH)
                self.assertEqual(connection.request, {
                    "v": 1, "token": KEY, "op": "check", "server": "demo-calendar",
                    "tool": "list_events", "source_revision": "source-1",
                })

    def test_cache_check_pins_exact_source_and_needs_no_upstream_schema_revision(self):
        self.run_cache_check(FakeSocket(self.clock, LOCAL_CHECK))

    def test_cache_check_withholds_on_refusal_or_older_broker_without_fallback(self):
        for code in ("denied", "unauthenticated", "approval_required", "source_changed",
                     "reauth_required", "invalid_request"):
            with self.subTest(code=code):
                reply = {"v": 1, "ok": False, "code": code, "dispatch": "not_sent"}
                with self.assertRaises(inventory.Incomplete) as failure:
                    self.run_cache_check(FakeSocket(self.clock, reply))
                self.assertEqual(failure.exception.reason, code)
                self.assertEqual(failure.exception.dispatch, "not_sent")

    def test_cache_check_rejects_other_shapes_eof_and_timeout(self):
        for reply, delay, reason in (
            (DISCOVERY, 0, "malformed_reply"),
            (dict(LOCAL_CHECK, status="fresh"), 0, "malformed_reply"),
            (dict(LOCAL_CHECK, data={}), 0, "malformed_reply"),
            (dict(LOCAL_CHECK, ok=1), 0, "malformed_reply"),
            ({"v": 1, "ok": False, "code": "denied", "dispatch": "unknown"}, 0, "malformed_reply"),
            (b"", 0, "unavailable"),
            (LOCAL_CHECK, 4, "deadline_exceeded"),
        ):
            with self.subTest(reply=reply, delay=delay):
                with self.assertRaisesRegex(inventory.Incomplete, reason):
                    self.run_cache_check(FakeSocket(self.clock, reply, delay=delay))

    def test_cache_check_refuses_a_trailing_reply_in_a_separate_read(self):
        success = json.dumps(LOCAL_CHECK).encode() + b"\n"
        refusal = b'{"v":1,"ok":false,"code":"denied","dispatch":"not_sent"}\n'
        with self.assertRaisesRegex(inventory.Incomplete, "malformed_reply"):
            self.run_cache_check(FakeSocket(self.clock, success + refusal, chunk_size=len(success)))

    def test_complete_cross_page_pins_query_and_revisions(self):
        first = event("a", START)
        second = event("b", START, "2030-01-03T00:00:00Z")
        discovery = FakeSocket(self.clock, DISCOVERY, delay=0.5, chunk_size=60)
        call_one = FakeSocket(self.clock, page([first], "next"), delay=1.0)
        call_two = FakeSocket(self.clock, page([second]), delay=2.0)
        result = self.run_scan(discovery, call_one, call_two)
        self.assertEqual(result, {"status": "complete", "window": WINDOW, "events": [first, second]})
        base = {"v": 1, "token": KEY, "server": "demo-calendar"}
        self.assertEqual(discovery.request, dict(base, op="discover"))
        self.assertEqual(discovery.timeouts[:4], [4.0, 4.0, 4.0, 3.5])
        self.assertEqual(call_one.timeouts, [3.5] * 3)
        self.assertEqual(call_two.timeouts, [2.5] * 3)
        call = dict(base, op="call", source_revision="source-1", tool="list_events", schema_revision="schema-1")
        query = dict(WINDOW, calendar_id="demo", page_size=25)
        self.assertEqual(call_one.request, dict(call, arguments=query))
        self.assertEqual(call_two.request, dict(call, arguments=dict(query, cursor="next")))

    def test_valid_empty_terminal_page_is_complete(self):
        result = self.run_scan(FakeSocket(self.clock, DISCOVERY), FakeSocket(self.clock, page()))
        self.assertEqual(result, {"status": "complete", "window": WINDOW, "events": []})

    def test_late_terminal_reply_does_not_complete_scan(self):
        result = self.run_scan(
            FakeSocket(self.clock, DISCOVERY, delay=1.0),
            FakeSocket(self.clock, page([event("a")], "next"), delay=2.0),
            FakeSocket(self.clock, page(), delay=1.01),
        )
        self.assert_incomplete(result, 2, "deadline_exceeded")

    def test_validation_cannot_complete_at_deadline(self):
        validate_page = inventory.validate_page

        def slow_validation(*args):
            result = validate_page(*args)
            self.clock.now += 0.5
            return result

        with patch.object(inventory, "validate_page", side_effect=slow_validation):
            result = self.run_scan(FakeSocket(self.clock, DISCOVERY, delay=1.0),
                                   FakeSocket(self.clock, page(), delay=2.5))
        self.assert_incomplete(result, 1, "deadline_exceeded")

    def test_late_discovery_never_opens_a_call_socket(self):
        result = self.run_scan(FakeSocket(self.clock, DISCOVERY, delay=4.0))
        self.assert_incomplete(result, 0, "deadline_exceeded")

    def test_pages_reject_malformed_coverage(self):
        invalid = [
            {"events": []},
            {"events": [], "next_cursor": ""},
            {"events": [], "next_cursor": False},
            {"events": "not a list", "next_cursor": None},
            page([event(str(i)) for i in range(26)])["data"],
            page([{}])["data"],
            page([event(" ")])["data"],
            page([event("a", "2030-01-01T09:00:00")])["data"],
            page([event("a", "2030-02-30T09:00:00Z")])["data"],
            page([event("a", end=START)])["data"],
            page([event("a", "2029-12-31T23:59:59Z")])["data"],
            page([event("a", END, END)])["data"],
            page([event("b"), event("a")])["data"],
        ]
        for data in invalid:
            with self.subTest(data=data):
                result = self.run_scan(FakeSocket(self.clock, DISCOVERY),
                                       FakeSocket(self.clock, dict(page(), data=data)))
                self.assert_incomplete(result, 1, "invalid_page")

    def test_duplicate_ids_and_non_increasing_order_across_pages(self):
        for row in (event("b", "2030-01-01T09:01:00Z"), event("a")):
            with self.subTest(row=row):
                result = self.run_scan(FakeSocket(self.clock, DISCOVERY),
                                       FakeSocket(self.clock, page([event("b")], "next")),
                                       FakeSocket(self.clock, page([row])))
                self.assert_incomplete(result, 2, "invalid_page")

    def test_cursor_cycle_checks_all_previous_cursors(self):
        result = self.run_scan(FakeSocket(self.clock, DISCOVERY),
                               FakeSocket(self.clock, page(cursor="a")),
                               FakeSocket(self.clock, page(cursor="b")),
                               FakeSocket(self.clock, page(cursor="a")))
        self.assert_incomplete(result, 3, "cursor_cycle")

    def test_page_cap_requires_a_terminal_tenth_page(self):
        for cursor in (None, "eleventh"):
            with self.subTest(cursor=cursor):
                pages = [FakeSocket(self.clock, page(cursor=str(i))) for i in range(1, 10)]
                result = self.run_scan(FakeSocket(self.clock, DISCOVERY), *pages,
                                       FakeSocket(self.clock, page(cursor=cursor)))
                if cursor is None:
                    self.assertEqual(result["status"], "complete")
                else:
                    self.assert_incomplete(result, 10, "page_limit_exceeded")

    def test_source_and_capability_errors_are_preserved_without_retry(self):
        for code, dispatch in (
            ("source_changed", "not_sent"), ("approval_required", "not_sent"),
            ("stale_capability", "not_sent"), ("deadline_exceeded", "unknown"),
            ("invalid_result", "sent"),
        ):
            with self.subTest(code=code):
                error = {"v": 1, "ok": False, "code": code, "dispatch": dispatch}
                call = FakeSocket(self.clock, error)
                result = self.run_scan(FakeSocket(self.clock, DISCOVERY),
                                       FakeSocket(self.clock, page([event("a")], "next")), call)
                self.assertEqual(call.request["source_revision"], "source-1")
                self.assert_incomplete(result, 2, code, dispatch=dispatch)

    def test_unsupported_and_malformed_discovery(self):
        for tools, reason in (
            ([], "tool_not_advertised"), ([TOOL, TOOL], "malformed_reply"),
            ([dict(TOOL, schema_revision="")], "malformed_reply"),
            ([dict(TOOL, input_schema={})], "malformed_reply"),
        ):
            with self.subTest(tools=tools):
                result = self.run_scan(FakeSocket(self.clock, dict(DISCOVERY, tools=tools)))
                self.assert_incomplete(result, 0, reason)

    def test_eof_bad_envelopes_and_oversize_reply_do_not_mean_empty(self):
        for reply, reason in (
            (b"", "unavailable"), (b"{}", "malformed_reply"), (b"\xff\n", "malformed_reply"),
            (b'{"v":1,"v":1,"ok":true,"data":{}}\n', "malformed_reply"),
            (dict(page(), ok=1), "malformed_reply"), (dict(page(), v=True), "malformed_reply"),
            (dict(page(), code="source_changed"), "malformed_reply"),
            (b" " * inventory.MAX_REPLY + b"\n", "reply_too_large"),
        ):
            with self.subTest(reason=reason):
                result = self.run_scan(FakeSocket(self.clock, DISCOVERY), FakeSocket(self.clock, reply))
                self.assert_incomplete(result, 1, reason)

    def test_window_requires_utc_positive_and_at_most_31_days(self):
        for start, end in (
            (START, START), (END, START), (START, "2030-02-01T00:00:00.000000001Z"),
            (START, "2030-02-01T01:00:00+01:00"),
        ):
            with self.subTest(start=start, end=end):
                result = self.run_scan(start=start, end=end)
                self.assertEqual(result, {"status": "incomplete", "window": {"start": start, "end": end},
                                          "page": 0, "reason": "invalid_window"})
        for start, end in (
            (START, "2030-02-01T00:00:00+00:00"),
            ("9999-12-30T23:59:59Z", "9999-12-31T23:59:59Z"),
        ):
            result = self.run_scan(FakeSocket(self.clock, DISCOVERY), FakeSocket(self.clock, page()),
                                   start=start, end=end)
            self.assertEqual(result["status"], "complete")

    def test_cli_accepts_key_from_stdin_or_a_private_file_only(self):
        with tempfile.TemporaryDirectory() as directory:
            secret_file = Path(directory) / "fixture-key"
            secret_file.write_text(KEY + "\n")
            secret_file.chmod(0o600)
            for key_args in ([], ["--key-file", str(secret_file)]):
                with self.subTest(key_args=key_args):
                    output = io.StringIO()
                    stdin = SimpleNamespace(buffer=io.BytesIO(KEY.encode() + b"\n"))
                    argv = [str(SCRIPT), PATH, START, END, *key_args]
                    with (patch.object(inventory.sys, "argv", argv), patch.object(inventory.sys, "stdin", stdin),
                          patch.object(inventory, "acquire", return_value={"status": "complete"}) as acquire,
                          redirect_stdout(output)):
                        self.assertEqual(inventory.main(), 0)
                    acquire.assert_called_once_with(PATH, KEY, START, END, server="demo-calendar")
                    self.assertNotIn(KEY, output.getvalue())
            secret_file.chmod(0o644)
            with self.assertRaisesRegex(inventory.Incomplete, "key_file_not_private"):
                inventory.read_key(secret_file)


if __name__ == "__main__":
    unittest.main()
