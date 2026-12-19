#!/usr/bin/env python3
"""Live HTTP/SSE reconnect & replay parity client for Patina multi-machine runs."""
from collections import deque
import http.client
import json
import os
import socket
import subprocess
import sys
import threading
import time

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
forced_modes = deque()  # queued "cursor" | "full" reconnect modes
active_sock = None


def _record_message_locked(target, msg, allow_provisional_overlap=False):
    global highest_seq
    mid = msg.get("message_id")
    seq = msg.get("sequence_id")
    mtype = msg.get("message_type")
    content = json.dumps(msg.get("content"), sort_keys=True)
    if mid is None or seq is None:
        malformed_errors.append(f"message missing id/seq: {msg}")
        return
    prev = target.get(mid)
    if prev is not None:
        prev_seq, prev_type, prev_content = prev
        # Tool-use assistant messages stream live with a provisional sequence_id
        # before the atomic tool-round commit assigns the final DB sequence_id.
        # Type and content must never diverge. When a queued provisional broadcast
        # overlaps an init snapshot that already holds the committed sequence,
        # keep the committed record instead of treating it as a regression.
        if prev_type != mtype or prev_content != content:
            malformed_errors.append(
                f"inconsistent payload/seq for {mid}: prev={prev} new={(seq, mtype, content)}"
            )
            return
        if seq < prev_seq:
            if allow_provisional_overlap:
                return
            malformed_errors.append(
                f"inconsistent payload/seq for {mid}: prev={prev} new={(seq, mtype, content)}"
            )
    target[mid] = (seq, mtype, content)
    if seq > highest_seq:
        highest_seq = seq


def record_message(msg, allow_provisional_overlap=False):
    with lock:
        _record_message_locked(seen_by_id, msg, allow_provisional_overlap=allow_provisional_overlap)


def apply_event(event_name, data_str, mode="initial", conn_state=None):
    global highest_seq, transcript_gen, event_count, seen_by_id
    global reconnect_count, incremental_reconnects, full_reconnects
    if not data_str:
        return
    # Heartbeat frames (`conversation_keep_alive`) emit plain-text `event: ping` / `data: ping`.
    if event_name == "ping":
        with lock:
            event_count += 1
        return
    try:
        payload = json.loads(data_str)
    except Exception as e:
        with lock:
            malformed_errors.append(
                f"malformed JSON in event={event_name}: {e} data={data_str[:120]!r}"
            )
        return
    if not isinstance(payload, dict):
        with lock:
            malformed_errors.append(
                f"non-object JSON envelope in event={event_name}: {type(payload).__name__}"
            )
        return

    with lock:
        event_count += 1

    if event_name == "init":
        coverage = payload.get("transcript_coverage")
        coverage_norm = (
            coverage.lower()
            if isinstance(coverage, str)
            else ("complete" if mode in ("initial", "full") else "preserve")
        )
        raw_init_msgs = payload.get("messages", [])
        raw_pending = payload.get("pending_events", [])
        if not isinstance(raw_init_msgs, list) or not isinstance(raw_pending, list):
            with lock:
                malformed_errors.append(
                    f"malformed init envelope types: messages={type(raw_init_msgs).__name__} pending_events={type(raw_pending).__name__}"
                )
            return
        init_msgs = []
        for item in raw_init_msgs:
            if not isinstance(item, dict):
                with lock:
                    malformed_errors.append(f"non-object message in init.messages: {item!r}")
                continue
            init_msgs.append(item)
        pending_msgs = []
        for p in raw_pending:
            if not isinstance(p, dict):
                with lock:
                    malformed_errors.append(f"non-object entry in init.pending_events: {p!r}")
                continue
            if p.get("type") == "message":
                pm = p.get("message")
                if not isinstance(pm, dict):
                    with lock:
                        malformed_errors.append(f"malformed message in init.pending_events: {p!r}")
                    continue
                pending_msgs.append(pm)

        # Validate monotonic sequence ordering within init.messages and pending_events.
        prev_snap_seq = 0
        for m in init_msgs:
            s = m.get("sequence_id")
            if isinstance(s, int):
                if s <= prev_snap_seq:
                    with lock:
                        malformed_errors.append(
                            f"non-monotonic init snapshot order: {prev_snap_seq} -> {s}"
                        )
                prev_snap_seq = s

        prev_pending_seq = 0
        for m in pending_msgs:
            s = m.get("sequence_id")
            if isinstance(s, int):
                if s < prev_pending_seq:
                    with lock:
                        malformed_errors.append(
                            f"non-monotonic pending_events replay order: {prev_pending_seq} -> {s}"
                        )
                prev_pending_seq = s

        with lock:
            prev_tg = transcript_gen
            tg = payload.get("transcript_generation")
            gen_changed = tg is not None and prev_tg is not None and tg != prev_tg
            if tg is not None:
                transcript_gen = tg
            last_seq = payload.get("last_sequence_id", 0)

            if coverage_norm == "complete" or gen_changed:
                # Authoritative complete snapshot replaces client-visible transcript state
                # so phantom/deleted messages cannot silently linger across full resyncs.
                new_seen = {}
                highest_seq = last_seq if isinstance(last_seq, int) else 0
                for m in init_msgs:
                    _record_message_locked(new_seen, m)
                for m in pending_msgs:
                    # `stream_conversation` snapshots pending events before reading SQLite, so
                    # pending replay may still hold a provisional sequence for an already-committed row.
                    _record_message_locked(new_seen, m, allow_provisional_overlap=True)
                seen_by_id = new_seen
            elif coverage_norm == "tail":
                # Bounded tail snapshot within the same generation: retain valid earlier
                # history strictly before the tail window and replace the suffix atomically.
                tail_seqs = [
                    m.get("sequence_id")
                    for m in init_msgs
                    if isinstance(m.get("sequence_id"), int)
                ]
                cutoff = min(tail_seqs) if tail_seqs else (last_seq if isinstance(last_seq, int) else 0)
                new_seen = {
                    mid: rec for mid, rec in seen_by_id.items() if rec[0] < cutoff
                }
                if isinstance(last_seq, int) and last_seq > highest_seq:
                    highest_seq = last_seq
                for m in init_msgs:
                    _record_message_locked(new_seen, m)
                for m in pending_msgs:
                    _record_message_locked(new_seen, m, allow_provisional_overlap=True)
                seen_by_id = new_seen
            else:
                # Incremental cursor replay ("preserve"): retain existing messages and merge deltas.
                if isinstance(last_seq, int) and last_seq > highest_seq:
                    highest_seq = last_seq
                for m in init_msgs:
                    _record_message_locked(seen_by_id, m, allow_provisional_overlap=True)
                for m in pending_msgs:
                    _record_message_locked(seen_by_id, m, allow_provisional_overlap=True)

            if conn_state is not None:
                init_watermark = max(
                    last_seq if isinstance(last_seq, int) else 0,
                    max(
                        (
                            m.get("sequence_id", 0)
                            for m in (init_msgs + pending_msgs)
                            if isinstance(m.get("sequence_id"), int)
                        ),
                        default=0,
                    ),
                )
                conn_state["init_watermark"] = init_watermark
                conn_state["init_ids"] = {
                    m["message_id"]
                    for m in (init_msgs + pending_msgs)
                    if isinstance(m.get("message_id"), str)
                }
                conn_state["overlap_max_seq"] = 0
                conn_state["live_max_seq"] = 0

            reconnect_count += 1
            # Count incremental cursor replay ONLY when the server actually served
            # incremental ("preserve") replay rather than falling back to a full snapshot.
            if mode == "cursor" and coverage_norm == "preserve":
                incremental_reconnects += 1
            elif mode == "full" and coverage_norm in ("complete", "tail"):
                full_reconnects += 1
    elif event_name == "message":
        m = payload.get("message")
        if not isinstance(m, dict):
            with lock:
                malformed_errors.append(
                    f"malformed message envelope (missing/non-object 'message'): {payload!r}"
                )
            return
        seq = payload.get("sequence_id")
        mid = m.get("message_id")
        msg_seq = m.get("sequence_id")
        effective_seq = msg_seq if isinstance(msg_seq, int) else (seq if isinstance(seq, int) else None)
        is_snapshot_overlap = False
        if conn_state is not None and effective_seq is not None:
            init_wm = conn_state.get("init_watermark", 0)
            init_ids = conn_state.get("init_ids", set())
            live_max = conn_state.get("live_max_seq", 0)
            is_snapshot_overlap = (
                live_max == 0
                and effective_seq <= init_wm
                and isinstance(mid, str)
                and mid in init_ids
            )
            if is_snapshot_overlap:
                overlap_max = conn_state.get("overlap_max_seq", 0)
                if effective_seq < overlap_max:
                    with lock:
                        malformed_errors.append(
                            f"out-of-order SSE snapshot-overlap delivery: seq={effective_seq} < overlap_max={overlap_max} mid={mid}"
                        )
                else:
                    conn_state["overlap_max_seq"] = effective_seq
            else:
                if effective_seq < live_max:
                    with lock:
                        malformed_errors.append(
                            f"out-of-order live SSE message delivery: seq={effective_seq} < prev_live={live_max} mid={mid}"
                        )
                else:
                    conn_state["live_max_seq"] = effective_seq
        record_message(m, allow_provisional_overlap=is_snapshot_overlap)
        if isinstance(seq, int):
            with lock:
                if seq > highest_seq:
                    highest_seq = seq


def decode_sse_line(raw_line):
    try:
        return raw_line.rstrip(b"\r").decode("utf-8", errors="strict")
    except UnicodeDecodeError as e:
        with lock:
            malformed_errors.append(f"invalid UTF-8 in SSE frame: {e}")
        return None


def trigger_reconnect(mode):
    """Explicitly close the current SSE socket so the reader reconnects in `mode`."""
    global active_sock
    with lock:
        forced_modes.append(mode)
        sock = active_sock
    if sock is not None:
        try:
            sock.shutdown(socket.SHUT_RDWR)
        except Exception:
            pass
        try:
            sock.close()
        except Exception:
            pass


def sse_reader_loop():
    global active_sock
    attempt = 0
    while not stop_sse.is_set():
        attempt += 1
        with lock:
            seq = highest_seq
            tg = transcript_gen
            requested = forced_modes.popleft() if forced_modes else None

        if requested == "cursor" and seq > 0 and tg is not None:
            mode = "cursor"
        elif requested == "full":
            mode = "full"
        elif attempt == 1:
            mode = "initial"
        elif seq > 0 and tg is not None and (attempt % 3 != 0):
            mode = "cursor"
        else:
            mode = "full"

        path = f"/api/conversations/{CONV_ID}/stream"
        if mode == "cursor":
            path += f"?after_event_sequence={seq}&transcript_generation={tg}"

        conn = None
        try:
            conn = http.client.HTTPConnection(HOST, PORT, timeout=4.0)
            conn.request("GET", path, headers={"Accept": "text/event-stream"})
            with lock:
                active_sock = conn.sock
            resp = conn.getresponse()
            if resp.status != 200:
                time.sleep(0.05)
                continue
            buf = b""
            event_name = "message"
            data_lines = []
            conn_state = {"live_max_seq": 0}
            while not stop_sse.is_set():
                chunk = resp.read1(1024) if hasattr(resp, "read1") else resp.read(256)
                if not chunk:
                    break
                buf += chunk
                while b"\n" in buf:
                    raw_line, buf = buf.split(b"\n", 1)
                    line = decode_sse_line(raw_line)
                    if line is None:
                        event_name = "message"
                        data_lines = []
                        continue
                    if line == "":
                        if data_lines:
                            apply_event(
                                event_name,
                                "\n".join(data_lines),
                                mode=mode,
                                conn_state=conn_state,
                            )
                        event_name = "message"
                        data_lines = []
                    elif line.startswith(":"):
                        continue
                    elif line.startswith("event:"):
                        event_name = line[6:].strip()
                    elif line.startswith("data:"):
                        data_lines.append(line[5:].lstrip(" "))
        except (OSError, http.client.HTTPException):
            time.sleep(0.05)
        except Exception as e:
            with lock:
                malformed_errors.append(f"unexpected SSE reader error: {type(e).__name__}: {e}")
            time.sleep(0.05)
        finally:
            with lock:
                if conn is not None and active_sock is conn.sock:
                    active_sock = None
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
    valid_ids = {user_msg_id, f"{CONV_ID}:{user_msg_id}"}
    while time.monotonic() < deadline:
        try:
            status, data = http_json("GET", f"/api/conversations/{CONV_ID}")
            if status == 200 and data:
                msgs = data.get("messages", [])
                conv = data.get("conversation", {})
                state = conv.get("state")
                state_type = state.get("type") if isinstance(state, dict) else state
                pos = next((i for i, m in enumerate(msgs) if m.get("message_id") in valid_ids), None)
                if pos is not None:
                    has_agent = any(m.get("message_type") == "agent" for m in msgs[pos + 1 :])
                    if has_agent and state_type == "idle":
                        return True
        except Exception:
            pass
        time.sleep(0.05)
    return False


def wait_for_reconnect_mode(mode, target_count, deadline):
    while time.monotonic() < deadline:
        with lock:
            current = incremental_reconnects if mode == "cursor" else full_reconnects
            if current >= target_count:
                return True
        time.sleep(0.03)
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
                    time.sleep(0.05)
                    continue
            except Exception:
                time.sleep(0.05)
        if not accepted:
            print(f"FAIL: could not post turn {mid} before deadline", file=sys.stderr)
            sys.exit(1)
        # Wait for completion on even turns and explicitly force both reconnect modes
        if i % 2 == 0:
            wait_turn_done(mid, time.monotonic() + 120.0)
            if i == 2:
                trigger_reconnect("cursor")
            elif i == 4:
                trigger_reconnect("full")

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

    # Ensure both incremental cursor replay AND full reconnect succeeded at least once
    for mode in ("cursor", "full"):
        with lock:
            have = incremental_reconnects if mode == "cursor" else full_reconnects
        if have < 1:
            trigger_reconnect(mode)
            wait_for_reconnect_mode(mode, 1, time.monotonic() + 10.0)

    # Give SSE reader a moment after settle to catch up to the authoritative highest sequence_id
    truth_max_seq = max((m["sequence_id"] for m in truth_msgs), default=0)
    catchup_deadline = time.monotonic() + 10.0
    while time.monotonic() < catchup_deadline:
        with lock:
            if highest_seq >= truth_max_seq and len(seen_by_id) == len(truth_msgs):
                break
        time.sleep(0.05)

    stop_sse.set()
    # Close active socket so reader exits promptly instead of waiting for 4s timeout
    with lock:
        sock = active_sock
    if sock is not None:
        try:
            sock.shutdown(socket.SHUT_RDWR)
        except Exception:
            pass
        try:
            sock.close()
        except Exception:
            pass
    reader.join(timeout=3.0)

    # === ASSERTIONS: EXACT SSE vs SQLITE/HTTP TRANSCRIPT PARITY ===
    if malformed_errors:
        print(f"FAIL: malformed/inconsistent SSE events: {malformed_errors[:5]}", file=sys.stderr)
        sys.exit(1)

    if incremental_reconnects < 1 or full_reconnects < 1:
        print(
            f"FAIL: did not exercise both reconnect modes (inc={incremental_reconnects}, full={full_reconnects})",
            file=sys.stderr,
        )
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

    # Two-way exact parity: zero missing persisted messages AND zero phantom extra SSE messages!
    with lock:
        sse_ids = set(seen_by_id.keys())
        truth_ids = set(truth_by_id.keys())
        missing_in_sse = sorted(truth_ids - sse_ids)
        extra_in_sse = sorted(sse_ids - truth_ids)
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
    if extra_in_sse:
        print(
            f"FAIL: SSE contained {len(extra_in_sse)} extra/phantom message(s) absent from SQLite: {extra_in_sse[:5]} "
            f"(reconnects={reconnect_count}, inc={incremental_reconnects}, full={full_reconnects})",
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
