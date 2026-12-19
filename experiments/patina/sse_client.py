#!/usr/bin/env python3
"""Live HTTP/SSE reconnect & replay parity client for Patina multi-machine runs."""
import http.client
import json
import os
import socket
import subprocess
import sys
import threading
import time
import urllib.parse

HOST = os.environ.get("PHOENIX_SSE_HOST", "server")
PORT = int(os.environ.get("PHOENIX_SSE_PORT", "8080"))
CONV_ID = os.environ.get("PHOENIX_SSE_CONV", "sse-conv")
TURNS = int(os.environ.get("PHOENIX_SSE_TURNS", "6"))
DO_SETTLE = os.environ.get("PHOENIX_SSE_SETTLE", "1") == "1"

lock = threading.Lock()
seen_by_id = {}  # message_id -> (sequence_id, message_type, content_json)
highest_seq = 0
transcript_gen = None
reconnect_count = 0
incremental_reconnects = 0
full_reconnects = 0
event_count = 0
malformed_errors = []
stop_sse = threading.Event()


def record_message(msg):
    global highest_seq
    mid = msg.get("message_id")
    seq = msg.get("sequence_id")
    mtype = msg.get("message_type")
    content = json.dumps(msg.get("content"), sort_keys=True)
    if mid is None or seq is None:
        malformed_errors.append(f"message missing id/seq: {msg}")
        return
    with lock:
        prev = seen_by_id.get(mid)
        if prev is not None:
            prev_seq, prev_type, prev_content = prev
            # Tool-use assistant messages stream live with a provisional sequence_id
            # before the atomic tool-round commit assigns the final DB sequence_id.
            # Type and content must never diverge, and sequence_id must never regress.
            if prev_type != mtype or prev_content != content or seq < prev_seq:
                malformed_errors.append(
                    f"inconsistent payload/seq for {mid}: prev={prev} new={(seq, mtype, content)}"
                )
        seen_by_id[mid] = (seq, mtype, content)
        if seq > highest_seq:
            highest_seq = seq


def apply_event(event_name, data_str):
    global highest_seq, transcript_gen, event_count
    if not data_str:
        return
    try:
        payload = json.loads(data_str)
    except Exception as e:
        malformed_errors.append(f"malformed JSON in event={event_name}: {e} data={data_str[:120]!r}")
        return

    with lock:
        event_count += 1

    if event_name == "init":
        tg = payload.get("transcript_generation")
        if tg is not None:
            with lock:
                transcript_gen = tg
        last_seq = payload.get("last_sequence_id", 0)
        with lock:
            if isinstance(last_seq, int) and last_seq > highest_seq:
                highest_seq = last_seq
        for m in payload.get("messages", []):
            record_message(m)
        for pending in payload.get("pending_events", []):
            if isinstance(pending, dict):
                ptype = pending.get("type")
                if ptype == "message" and "message" in pending:
                    record_message(pending["message"])
    elif event_name == "message":
        m = payload.get("message")
        if isinstance(m, dict):
            record_message(m)
        seq = payload.get("sequence_id")
        if isinstance(seq, int):
            with lock:
                if seq > highest_seq:
                    highest_seq = seq


def sse_reader_loop():
    global reconnect_count, incremental_reconnects, full_reconnects
    attempt = 0
    while not stop_sse.is_set():
        attempt += 1
        with lock:
            seq = highest_seq
            tg = transcript_gen
        # Alternate incremental cursor replay (after_event_sequence) and full reconnect
        use_cursor = seq > 0 and tg is not None and (attempt % 3 != 0)
        path = f"/api/conversations/{CONV_ID}/stream"
        if use_cursor:
            path += f"?after_event_sequence={seq}&transcript_generation={tg}"
            with lock:
                incremental_reconnects += 1
        elif attempt > 1:
            with lock:
                full_reconnects += 1

        conn = None
        try:
            conn = http.client.HTTPConnection(HOST, PORT, timeout=4.0)
            conn.request("GET", path, headers={"Accept": "text/event-stream"})
            resp = conn.getresponse()
            if resp.status != 200:
                time.sleep(0.05)
                continue
            with lock:
                reconnect_count += 1
            buf = b""
            event_name = "message"
            data_lines = []
            while not stop_sse.is_set():
                chunk = resp.read1(1024) if hasattr(resp, "read1") else resp.read(256)
                if not chunk:
                    break
                buf += chunk
                while b"\n" in buf:
                    raw_line, buf = buf.split(b"\n", 1)
                    line = raw_line.rstrip(b"\r").decode("utf-8", errors="strict")
                    if line == "":
                        if data_lines:
                            apply_event(event_name, "\n".join(data_lines))
                        event_name = "message"
                        data_lines = []
                    elif line.startswith(":"):
                        continue
                    elif line.startswith("event:"):
                        event_name = line[6:].strip()
                    elif line.startswith("data:"):
                        data_lines.append(line[5:].lstrip(" "))
        except Exception:
            time.sleep(0.05)
        finally:
            if conn is not None:
                try:
                    conn.close()
                except Exception:
                    pass


def http_json(method, path, body=None, timeout=5.0):
    conn = http.client.HTTPConnection(HOST, PORT, timeout=timeout)
    try:
        headers = {"Content-Type": "application/json"} if body is not None else {}
        payload = json.dumps(body).encode("utf-8") if body is not None else None
        conn.request(method, path, body=payload, headers=headers)
        resp = conn.getresponse()
        raw = resp.read()
        data = json.loads(raw.decode("utf-8")) if raw else None
        return resp.status, data
    finally:
        conn.close()


def wait_turn_done(user_msg_id, deadline):
    while time.monotonic() < deadline:
        try:
            status, data = http_json("GET", f"/api/conversations/{CONV_ID}")
            if status == 200 and data:
                msgs = data.get("messages", [])
                conv = data.get("conversation", {})
                state = conv.get("state")
                state_type = state.get("type") if isinstance(state, dict) else state
                pos = next((i for i, m in enumerate(msgs) if m.get("message_id") == user_msg_id), None)
                if pos is not None:
                    has_agent = any(m.get("message_type") == "agent" for m in msgs[pos + 1 :])
                    if has_agent and state_type == "idle":
                        return True
        except Exception:
            pass
        time.sleep(0.05)
    return False


def main():
    reader = threading.Thread(target=sse_reader_loop, daemon=True)
    reader.start()

    # Wait for initial SSE init event
    t0 = time.monotonic()
    while time.monotonic() - t0 < 15.0:
        with lock:
            if reconnect_count >= 1:
                break
        time.sleep(0.03)

    posted_ids = []
    for i in range(1, TURNS + 1):
        mid = f"sse-user-{i}"
        posted_ids.append(mid)
        # Retry idempotent POST /chat across transient network resets / pauses / server restarts
        accepted = False
        deadline = time.monotonic() + 180.0
        while time.monotonic() < deadline:
            try:
                status, body = http_json(
                    "POST",
                    f"/api/conversations/{CONV_ID}/chat",
                    {"text": f"hello sse turn {i}", "message_id": mid},
                )
                if status in (200, 202):
                    accepted = True
                    break
                if status == 409:
                    # Wait briefly if previous turn is still finishing
                    time.sleep(0.05)
                    continue
            except Exception:
                time.sleep(0.05)
        if not accepted:
            print(f"FAIL: could not post turn {mid} before deadline", file=sys.stderr)
            sys.exit(1)
        # Force periodic reconnects mid-turn by waiting for turn completion on even turns
        if i % 2 == 0:
            wait_turn_done(mid, time.monotonic() + 120.0)

    # End injected faults and wait for server readiness
    if DO_SETTLE:
        r = subprocess.run(["patina", "ctl", "settle", "30"], capture_output=True, text=True)
        if r.returncode != 0:
            print(f"FAIL: patina ctl settle failed: {r.stderr}", file=sys.stderr)
            sys.exit(1)

    # Wait for server to finish all in-flight turns cleanly
    final_deadline = time.monotonic() + 20.0
    truth_msgs = None
    while time.monotonic() < final_deadline:
        try:
            status, data = http_json("GET", f"/api/conversations/{CONV_ID}")
            if status == 200 and data:
                conv = data.get("conversation", {})
                state = conv.get("state")
                state_type = state.get("type") if isinstance(state, dict) else state
                msgs = data.get("messages", [])
                if state_type == "idle":
                    truth_msgs = msgs
                    break
        except Exception:
            pass
        time.sleep(0.05)

    if truth_msgs is None:
        print("FAIL: server never reached idle after settle", file=sys.stderr)
        sys.exit(1)

    # Give SSE reader a moment after settle to catch up to the authoritative highest sequence_id
    truth_max_seq = max((m["sequence_id"] for m in truth_msgs), default=0)
    catchup_deadline = time.monotonic() + 10.0
    while time.monotonic() < catchup_deadline:
        with lock:
            if highest_seq >= truth_max_seq and len(seen_by_id) >= len(truth_msgs):
                break
        time.sleep(0.05)

    stop_sse.set()
    reader.join(timeout=3.0)

    # === ASSERTIONS: EXACT SSE vs SQLITE/HTTP TRANSCRIPT PARITY ===
    if malformed_errors:
        print(f"FAIL: malformed/inconsistent SSE events: {malformed_errors[:5]}", file=sys.stderr)
        sys.exit(1)

    truth_by_id = {}
    prev_seq = 0
    for m in truth_msgs:
        mid = m["message_id"]
        seq = m["sequence_id"]
        if seq <= prev_seq:
            print(f"FAIL: non-monotonic sequence_id in SQLite/HTTP: {prev_seq} -> {seq}", file=sys.stderr)
            sys.exit(1)
        prev_seq = seq
        if mid in truth_by_id:
            print(f"FAIL: duplicate message_id in SQLite/HTTP: {mid}", file=sys.stderr)
            sys.exit(1)
        truth_by_id[mid] = (seq, m["message_type"], json.dumps(m["content"], sort_keys=True))

    # Every posted user message must appear exactly once in truth (direct turns
    # namespace message_id as "<conv_id>:<id>", steered turns keep "<id>").
    missing_posted = []
    duplicate_posted = []
    for pid in posted_ids:
        matches = [k for k in truth_by_id if k == pid or k == f"{CONV_ID}:{pid}"]
        if not matches:
            missing_posted.append(pid)
        elif len(matches) > 1:
            duplicate_posted.append((pid, matches))
    if missing_posted or duplicate_posted:
        print(
            f"FAIL: posted user messages integrity: missing={missing_posted} dup={duplicate_posted}",
            file=sys.stderr,
        )
        sys.exit(1)

    # Every persisted message must have been observed over SSE with exact matching payload!
    with lock:
        sse_ids = set(seen_by_id.keys())
        missing_in_sse = sorted(set(truth_by_id.keys()) - sse_ids)
        mismatched = [
            (mid, truth_by_id[mid], seen_by_id[mid])
            for mid in truth_by_id
            if mid in seen_by_id and truth_by_id[mid] != seen_by_id[mid]
        ]

    if missing_in_sse:
        print(
            f"FAIL: SSE missed {len(missing_in_sse)} persisted message(s): {missing_in_sse[:5]} "
            f"(reconnects={reconnect_count}, inc={incremental_reconnects}, full={full_reconnects}, "
            f"sse_max_seq={highest_seq}, truth_max_seq={truth_max_seq})",
            file=sys.stderr,
        )
        sys.exit(1)
    if mismatched:
        print(f"FAIL: SSE payload mismatch vs SQLite: {mismatched[:3]}", file=sys.stderr)
        sys.exit(1)

    print(
        f"SSE_PARITY_OK msgs={len(truth_by_id)} events={event_count} "
        f"reconnects={reconnect_count} inc={incremental_reconnects} full={full_reconnects}"
    )


if __name__ == "__main__":
    main()
