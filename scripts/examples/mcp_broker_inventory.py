#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = []
# ///
# Synthetic fixture only. On Linux or macOS, provision its key in a private
# file owned by you (mode 0600). Supply the path, never the key, in argv:
#   uv run --script scripts/examples/mcp_broker_inventory.py \
#     /absolute/private-fixture-dir/broker.sock 2030-01-01T00:00:00Z \
#     2030-01-02T00:00:00Z --key-file /absolute/private-fixture-dir/client.key
# Or omit --key-file and redirect stdin from that file. The key is one line
# of 64 lowercase hex characters. See docs/mcp-broker-client.md for the fixture.
"""Read the synthetic demo calendar through the local MCP broker."""

import argparse
import json
import os
import re
import socket
import stat
import sys
import time
from datetime import datetime, timedelta

PAGE_SIZE = 25
MAX_PAGES = 10
MAX_REQUEST = 64 * 1024
MAX_REPLY = 256 * 1024
KEY = re.compile(rb"[0-9a-f]{64}")
UTC = re.compile(r"([0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2})(?:\.([0-9]+))?(?:Z|\+00:00)")
BROKER_CODES = {
    "approval_required", "source_changed", "stale_capability", "reauth_required",
    "denied", "unauthenticated", "invalid_request", "unsupported_version", "busy",
    "unavailable", "upstream_forbidden", "tool_rejected", "invalid_result",
    "too_large", "deadline_exceeded",
}


class Incomplete(Exception):
    def __init__(self, reason, dispatch=None):
        super().__init__(reason)
        self.reason = reason
        self.dispatch = dispatch


def incomplete(window, page, error):
    result = {"status": "incomplete", "window": window, "page": page, "reason": error.reason}
    if error.dispatch is not None:
        result["dispatch"] = error.dispatch
    return result


def read_key(path):
    try:
        if path is None:
            raw = sys.stdin.buffer.readline(66)
        else:
            def open_key(name, flags):
                return os.open(name, flags | os.O_NOFOLLOW | os.O_NONBLOCK)

            with open(path, "rb", opener=open_key) as key_file:
                info = os.fstat(key_file.fileno())
                if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid()
                        or info.st_mode & 0o077):
                    raise Incomplete("key_file_not_private")
                raw = key_file.read(66)
    except OSError:
        raise Incomplete("key_unavailable") from None
    raw = raw.removesuffix(b"\n")
    if not KEY.fullmatch(raw):
        raise Incomplete("invalid_key")
    return raw.decode("ascii")


def unique_object(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("duplicate JSON key")
    return result


def reject_constant(_):
    raise ValueError("not a JSON number")


def exchange(path, request, remaining):
    remaining()
    payload = json.dumps(request, separators=(",", ":")).encode("utf-8") + b"\n"
    if len(payload) > MAX_REQUEST:
        raise Incomplete("request_too_large")

    remaining()
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as conn:
            conn.settimeout(remaining())
            conn.connect(path)
            conn.settimeout(remaining())
            conn.sendall(payload)
            frame = bytearray()
            while len(frame) < MAX_REPLY:
                conn.settimeout(remaining())
                chunk = conn.recv(min(8192, MAX_REPLY - len(frame)))
                if not chunk:
                    raise Incomplete("malformed_reply" if frame else "unavailable")
                frame.extend(chunk)
                if b"\n" in chunk:
                    remaining()
                    break
            else:
                raise Incomplete("reply_too_large")
            if request["op"] == "check":
                conn.settimeout(remaining())
                if conn.recv(1):
                    raise Incomplete("malformed_reply")
    except TimeoutError:
        raise Incomplete("deadline_exceeded") from None
    except OSError:
        raise Incomplete("unavailable") from None

    try:
        if frame.count(b"\n") != 1 or not frame.endswith(b"\n"):
            raise ValueError("expected one LF-terminated reply")
        reply = json.loads(frame.decode("utf-8"), object_pairs_hook=unique_object,
                           parse_constant=reject_constant)
    except (ValueError, RecursionError):
        raise Incomplete("malformed_reply") from None
    remaining()
    if (not isinstance(reply, dict) or type(reply.get("v")) is not int
            or reply["v"] != 1 or type(reply.get("ok")) is not bool):
        raise Incomplete("malformed_reply")
    op = request["op"]
    if not reply["ok"]:
        code, dispatch = reply.get("code"), reply.get("dispatch")
        if (reply.keys() != {"v", "ok", "code", "dispatch"}
                or not isinstance(code, str) or code not in BROKER_CODES
                or dispatch not in ("not_sent", "sent", "unknown")
                or (op == "check" and dispatch != "not_sent")):
            raise Incomplete("malformed_reply")
        raise Incomplete(code, dispatch)
    fields = {"discover": {"source_revision", "tools"}, "call": {"data"}, "check": {"status"}}
    if (reply.keys() != {"v", "ok"} | fields[op]
            or (op == "check" and reply["status"] != "locally_eligible")):
        raise Incomplete("malformed_reply")
    return reply


def check_cached_source(path, token, *, server, tool, source_revision, remaining):
    """Require local approval for an already acquired source or raise Incomplete."""
    if not os.path.isabs(path) or "\0" in path:
        raise Incomplete("invalid_socket_path")
    exchange(path, {"v": 1, "token": token, "op": "check", "server": server,
                    "tool": tool, "source_revision": source_revision}, remaining)


def select_tool(reply):
    source, tools = reply.get("source_revision"), reply.get("tools")
    if not isinstance(source, str) or not source or not isinstance(tools, list):
        raise Incomplete("malformed_reply")
    catalog = {}
    for tool in tools:
        if not isinstance(tool, dict):
            raise Incomplete("malformed_reply")
        name, revision, schema = tool.get("name"), tool.get("schema_revision"), tool.get("input_schema")
        if (not isinstance(name, str) or not name.strip() or name in catalog
                or not isinstance(revision, str) or not revision
                or not isinstance(schema, dict) or schema.get("type") != "object"):
            raise Incomplete("malformed_reply")
        catalog[name] = revision
    if "list_events" not in catalog:
        raise Incomplete("tool_not_advertised")
    return source, catalog["list_events"]


def timestamp(value):
    match = UTC.fullmatch(value) if isinstance(value, str) else None
    if not match:
        raise ValueError("expected a UTC timestamp")
    # Compare fractional seconds without rounding timestamps to microseconds.
    return datetime.fromisoformat(match[1] + "+00:00"), (match[2] or "").rstrip("0")


def validate_page(data, lower, upper, events, seen_ids, last, seen_cursors):
    if not isinstance(data, dict) or "next_cursor" not in data:
        raise Incomplete("invalid_page")
    rows, cursor = data.get("events"), data["next_cursor"]
    if (not isinstance(rows, list) or len(rows) > PAGE_SIZE
            or (cursor is not None and (not isinstance(cursor, str) or not cursor))):
        raise Incomplete("invalid_page")
    if cursor is not None and cursor in seen_cursors:
        raise Incomplete("cursor_cycle")

    for row in rows:
        if not isinstance(row, dict):
            raise Incomplete("invalid_page")
        event_id = row.get("id")
        if not isinstance(event_id, str) or not event_id.strip() or event_id in seen_ids:
            raise Incomplete("invalid_page")
        try:
            start, end = timestamp(row.get("start")), timestamp(row.get("end"))
        except ValueError:
            raise Incomplete("invalid_page") from None
        order = (start, event_id)
        if not lower <= start < upper or end < start or (last is not None and order <= last):
            raise Incomplete("invalid_page")
        last = order
        seen_ids.add(event_id)
        events.append({field: row[field] for field in ("id", "start", "end")})
    return cursor, last


def acquire(path, token, start, end, *, server="demo-calendar", clock=time.monotonic):
    """Return one coverage report. Page 0 means discovery or local input failure."""
    deadline = clock() + 4.0

    def remaining():
        seconds = deadline - clock()
        if seconds <= 0:
            raise Incomplete("deadline_exceeded")
        return seconds

    window = {"start": start, "end": end}
    page = 0
    try:
        if not os.path.isabs(path) or "\0" in path:
            raise Incomplete("invalid_socket_path")
        try:
            lower, upper = timestamp(start), timestamp(end)
        except ValueError:
            raise Incomplete("invalid_window") from None
        whole_seconds = upper[0] - lower[0]
        max_window = timedelta(days=31)
        if (lower >= upper or whole_seconds > max_window
                or (whole_seconds == max_window and upper[1] > lower[1])):
            raise Incomplete("invalid_window")

        base = {"v": 1, "token": token, "server": server}
        source, schema = select_tool(exchange(path, dict(base, op="discover"), remaining))
        remaining()
        call = dict(base, op="call", source_revision=source, tool="list_events", schema_revision=schema)
        query = dict(calendar_id="demo", start=start, end=end, page_size=PAGE_SIZE)
        events, seen_ids, seen_cursors = [], set(), set()
        cursor, last = None, None
        for page in range(1, MAX_PAGES + 1):
            arguments = query if cursor is None else dict(query, cursor=cursor)
            reply = exchange(path, dict(call, arguments=arguments), remaining)
            cursor, last = validate_page(reply.get("data"), lower, upper, events, seen_ids, last, seen_cursors)
            remaining()
            if cursor is None:
                return {"status": "complete", "window": window, "events": events}
            seen_cursors.add(cursor)
        raise Incomplete("page_limit_exceeded")
    except Incomplete as error:
        if clock() >= deadline:
            error = Incomplete("deadline_exceeded")
        return incomplete(window, page, error)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("socket_path", help="absolute path to the private Unix socket")
    parser.add_argument("start", help="inclusive UTC window start")
    parser.add_argument("end", help="exclusive UTC window end")
    parser.add_argument("--server", default="demo-calendar", help="broker server alias")
    parser.add_argument("--key-file", help="private key file (default: read from stdin)")
    args = parser.parse_args()
    try:
        token = read_key(args.key_file)
    except Incomplete as error:
        result = incomplete({"start": args.start, "end": args.end}, 0, error)
    else:
        result = acquire(args.socket_path, token, args.start, args.end, server=args.server)
    print(json.dumps(result))
    return 0 if result["status"] == "complete" else 1


if __name__ == "__main__":
    raise SystemExit(main())
