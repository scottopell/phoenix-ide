#!/usr/bin/env python3
"""Ember-shaped load benchmark on a disposable Phoenix instance.

Owns everything it touches: --workdir holds the database, HOME, data directory
and log. It never reads or writes another Phoenix database.

  ember_load_benchmark.py seed    --binary BIN --workdir DIR
  ember_load_benchmark.py measure --binary BIN --workdir DIR --out raw.json
"""
from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import random
import shutil
import signal
import socket
import sqlite3
import subprocess
import time
import urllib.parse
import urllib.request
import uuid
from pathlib import Path

NOW = "2026-11-01T00:00:00+00:00"
SEGMENTS, MESSAGES = 76, 76_319
ORDINARY_PRODUCTS, ORDINARY_ROOTS, SUB_AGENTS = 340, 1_714, 11_254
FILLER_PER_MESSAGE = 2
MIN_FREE_BYTES = 18 * 2**30
# (type, weight, mean content bytes), the shape of Ember's stored history.
KINDS = [("agent", 34_447, 641), ("tool", 29_119, 3_916), ("user", 12_574, 441)]


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class Server:
    def __init__(self, binary: Path, workdir: Path):
        home = workdir / "home"
        home.mkdir(parents=True, exist_ok=True)
        self.port = free_port()
        self.log = workdir / "server.log"
        self.log.unlink(missing_ok=True)
        env = {
            "PATH": "/usr/bin:/bin", "HOME": str(home), "TMPDIR": os.environ.get("TMPDIR", "/tmp"),
            "PHOENIX_PORT": str(self.port), "PHOENIX_BIND_ADDR": "127.0.0.1", "PHOENIX_PASSWORD": "",
            "PHOENIX_DB_PATH": str(workdir / "bench.db"), "PHOENIX_DATA_DIR": str(workdir / "data"),
            "PHOENIX_LOG_FILE": str(self.log), "PHOENIX_LOG_STDOUT": "false",
            "PHOENIX_FATAL_LOG_FILE": str(workdir / "fatal.log"), "PHOENIX_ENABLE_MOCK_MODEL": "1",
            "RUST_LOG": "warn",
        }
        self.proc = subprocess.Popen([str(binary)], env=env, stdin=subprocess.DEVNULL,
                                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        deadline = time.time() + 600
        while True:
            try:
                self.get("/api/version")
                return
            except OSError:
                if self.proc.poll() is not None or time.time() > deadline:
                    raise SystemExit(f"server did not start, exit={self.proc.poll()}, log={self.log}")
                time.sleep(0.2)

    def request(self, method: str, path: str, body: object = None) -> tuple[float, bytes]:
        data = None if body is None else json.dumps(body).encode()
        req = urllib.request.Request(f"http://127.0.0.1:{self.port}{path}", data=data, method=method,
                                     headers={"Content-Type": "application/json"})
        started = time.perf_counter()
        with urllib.request.urlopen(req, timeout=120) as response:
            payload = response.read()
        return (time.perf_counter() - started) * 1000, payload

    def get(self, path: str) -> tuple[float, bytes]:
        return self.request("GET", path)

    def cpu_seconds(self) -> float:
        out = subprocess.run(["ps", "-o", "cputime=", "-p", str(self.proc.pid)],
                             capture_output=True, text=True, check=False).stdout.strip()
        total = 0.0
        for part in out.replace("-", ":").split(":"):
            total = total * 60 + float(part or 0)
        return total

    def settle(self, limit: float = 900) -> bool:
        """Wait for startup work (search indexing) to leave the CPU idle."""
        deadline, quiet, last = time.time() + limit, 0, self.cpu_seconds()
        while time.time() < deadline:
            time.sleep(2)
            now = self.cpu_seconds()
            quiet = quiet + 1 if now - last < 0.2 else 0
            last = now
            if quiet >= 4:
                return True
        return False

    def stop(self) -> None:
        self.proc.send_signal(signal.SIGTERM)
        try:
            self.proc.wait(30)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait()


def content(rng: random.Random, kind: str, size: int) -> str:
    n = max(16, int(rng.expovariate(1 / size)))
    text = ("lorem ipsum dolor sit amet " * (n // 27 + 1))[:n]
    if kind == "agent":
        return json.dumps([{"type": "text", "text": text}])
    if kind == "tool":
        return json.dumps({"tool_use_id": f"call_{rng.getrandbits(48):x}", "content": text, "is_error": False})
    if kind == "continuation":
        return json.dumps({"summary": text})
    return json.dumps({"text": text})


def require_free_disk(workdir: Path) -> None:
    free = shutil.disk_usage(workdir).free
    if free < MIN_FREE_BYTES:
        raise SystemExit(f"stopping: {free / 2**30:.0f} GB free, floor is {MIN_FREE_BYTES / 2**30:.0f} GB")


def seed(binary: Path, workdir: Path) -> None:
    require_free_disk(workdir)
    server = Server(binary, workdir)
    coordinator = json.loads(server.request("POST", "/api/global/coordinator")[1])["conversation"]
    server.stop()
    rng = random.Random(1)
    db = sqlite3.connect(workdir / "bench.db")
    triggers = db.execute("SELECT name, sql FROM sqlite_master WHERE type='trigger'").fetchall()
    db.execute("PRAGMA foreign_keys=OFF")
    for name, _ in triggers:
        db.execute(f'DROP TRIGGER "{name}"')
    pid, scope, language = db.execute(
        "SELECT product_conversation_id, work_scope_id, llm_language FROM conversations WHERE id=?",
        (coordinator["id"],)).fetchone()

    def conversation(cid, product, role, parent, successor, head, work_scope):
        db.execute(
            "INSERT INTO conversations (id, slug, title, parent_conversation_id, user_initiated, state, state_kind,"
            " state_updated_at, created_at, updated_at, archived, llm_language, cm_kind, runtime_role, coordinator_head,"
            " product_conversation_id, continued_in_conv_id, work_scope_id, transcript_generation)"
            " VALUES (?,?,?,?,?,?,?,?,?,?,0,?,'explore',?,?,?,?,?,1)",
            (cid, cid, cid, parent, int(role == "user"),
             *(('{"type":"idle"}', "idle") if not successor else ('{"type":"context_exhausted","summary":"s"}', "context_exhausted")),
             NOW, NOW, NOW, language, role, head, product, successor, work_scope))

    def message(cid, seq, kind, size):
        mid = str(uuid.UUID(int=rng.getrandbits(128), version=4))
        db.execute("INSERT INTO messages (message_id, conversation_id, sequence_id, message_type, content, created_at,"
                   " origin_kind) VALUES (?,?,?,?,?,?,'unknown_historical')",
                   (mid, cid, seq, kind, content(rng, kind, size), NOW))
        return mid

    # The live head keeps its identity and becomes the newest segment.
    ids = [str(uuid.UUID(int=rng.getrandbits(128), version=4)) for _ in range(SEGMENTS - 1)] + [coordinator["id"]]
    for i in range(SEGMENTS - 2, -1, -1):
        conversation(ids[i], pid, "coordinator", None, ids[i + 1], 0, scope)
    roots: list[str] = []
    per = ORDINARY_ROOTS // ORDINARY_PRODUCTS
    for p in range(ORDINARY_PRODUCTS):
        product, ws = f"p{p:04d}-{uuid.UUID(int=p)}", f"ws-{p:04d}"
        db.execute("INSERT INTO product_conversations (id, kind, ordinary_lifecycle) VALUES (?,'ordinary',?)",
                   (product, "open" if p < 21 else "history"))
        db.execute("INSERT INTO work_scopes (id, authority_kind, created_at, updated_at, environment_kind, cwd)"
                   " VALUES (?,'direct',?,?,'unowned_cwd','/tmp')", (ws, NOW, NOW))
        db.execute("INSERT INTO product_conversation_work_scopes VALUES (?,?)", (ws, product))
        count = per + (p < ORDINARY_ROOTS % ORDINARY_PRODUCTS)
        chain = [str(uuid.UUID(int=rng.getrandbits(128), version=4)) for _ in range(count)]
        for i in range(count - 1, -1, -1):
            conversation(chain[i], product, "user", None, chain[i + 1] if i + 1 < count else None, 0, ws)
        roots += chain
    for i in range(SUB_AGENTS):
        parent = rng.choice(roots)
        product, ws = db.execute("SELECT product_conversation_id, work_scope_id FROM conversations WHERE id=?", (parent,)).fetchone()
        conversation(f"sub-{i:05d}-{uuid.UUID(int=i)}", product, "sub_agent", parent, None, 0, ws)
    weights = [w for _, w, _ in KINDS]
    sequence = dict.fromkeys(roots, 0)
    previous_summary = None
    for index, cid in enumerate(ids):
        count = MESSAGES // SEGMENTS + (index < MESSAGES % SEGMENTS)
        first = None
        for seq in range(1, count + 1):
            last = seq == count and index < SEGMENTS - 1
            kind, _, size = ("continuation", 0, 39_876) if last else rng.choices(KINDS, weights)[0]
            if seq == 1:
                kind, size = "user", 39_876
            mid = message(cid, seq, kind, size)
            first = first or mid
            # Other conversations write between Ember's messages, so its rows are scattered.
            for _ in range(FILLER_PER_MESSAGE):
                root = rng.choice(roots)
                sequence[root] += 1
                message(root, sequence[root], *[(k, s) for k, _, s in rng.choices(KINDS, weights)][0])
        if previous_summary:
            db.execute("INSERT INTO completed_continuation_handoffs VALUES (?,?,?,?,'user_authorized_instruction')",
                       (ids[index - 1], cid, previous_summary, first))
        previous_summary = mid
        db.commit()
        require_free_disk(workdir)
    for _, sql in triggers:
        db.execute(sql)
    db.commit()
    bad = db.execute("PRAGMA foreign_key_check").fetchmany(3)
    db.execute("PRAGMA wal_checkpoint(TRUNCATE)")
    db.close()
    if bad:
        raise SystemExit(f"fixture violates foreign keys: {bad}")
    server = Server(binary, workdir)
    print("settled after seeding:", server.settle())
    server.stop()


def percentile(values: list[float], q: float) -> float:
    ordered = sorted(values)
    return ordered[min(len(ordered) - 1, int(q * len(ordered)))]


def measure(binary: Path, workdir: Path, samples: int, out: Path) -> None:
    server = Server(binary, workdir)
    try:
        settled = server.settle()
        head = json.loads(server.request("POST", "/api/global/coordinator")[1])["conversation"]["id"]
        history = ("POST", "/api/global/coordinator/reads/history?message_limit=50", {"reference": head})
        raw: dict[str, list[float]] = {}
        first = json.loads(server.request(*history)[1])
        shape = {"segments": len(first["segments"]), "messages": sum(len(s["messages"]) for s in first["segments"]),
                 "has_older": first["has_older"]}
        raw["history_first_page"] = [server.request(*history)[0] for _ in range(samples)]
        older = ("POST", history[1] + "&before=" + urllib.parse.quote(first["before"], safe=""), history[2])
        raw["history_second_page"] = [server.request(*older)[0] for _ in range(samples)]
        raw["coordinator_post"] = [server.request("POST", "/api/global/coordinator")[0] for _ in range(samples)]
        raw["sidebar_list"] = [server.get("/api/product-conversations")[0] for _ in range(max(5, samples // 5))]
        contended = []
        with concurrent.futures.ThreadPoolExecutor(3) as pool:
            for _ in range(max(5, samples // 5)):
                lists = [pool.submit(server.get, "/api/product-conversations") for _ in range(3)]
                time.sleep(0.05)
                contended.append(server.request(*history)[0])
                concurrent.futures.wait(lists)
        raw["history_with_3_lists"] = contended
        payload = len(server.request(*history)[1])
    finally:
        server.stop()
    report = {"binary": str(binary), "settled": settled, "load_average": os.getloadavg(), "shape": shape,
              "history_bytes": payload, "raw_ms": raw}
    out.write_text(json.dumps(report, indent=1))
    print("settled", settled, "shape", shape, "bytes", payload, "load", os.getloadavg())
    for name, values in raw.items():
        print(f"{name:22} n={len(values):3} p50={percentile(values, .5):8.1f} p95={percentile(values, .95):8.1f} max={max(values):8.1f} ms")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("action", choices=["seed", "measure"])
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--workdir", type=Path, required=True)
    parser.add_argument("--samples", type=int, default=30)
    parser.add_argument("--out", type=Path, default=Path("raw.json"))
    args = parser.parse_args()
    args.workdir.mkdir(parents=True, exist_ok=True)
    if args.action == "seed":
        seed(args.binary.resolve(), args.workdir.resolve())
    else:
        measure(args.binary.resolve(), args.workdir.resolve(), args.samples, args.out)


if __name__ == "__main__":
    main()
