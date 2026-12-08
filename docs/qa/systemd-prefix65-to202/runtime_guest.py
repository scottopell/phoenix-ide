#!/usr/bin/env python3
"""Export a disposable synthetic prefix-201 DB in the authorized Linux guest.

This is fixture preparation only. It never starts Phoenix, a VM, systemd, or a
provider. Its only child process is the exact pinned frozen201 binary with the
historical --migrate-only CLI, against a fresh isolated database.

Offline private current-catalog preparation (no guest, process or database access):
  runtime_guest.py private-seed --plan PRIVATE_PLAN.json --output PRIVATE_SEED.sql
PRIVATE_PLAN must set "catalog": "current-main". Output is exclusive mode0600.
It changes only the three model pins to claude-sonnet-5-5, retaining the pinned
lifecycle SQL. It neither validates a current-main schema nor issues a receipt;
that candidate's migration/fixture admission remains the private integration
owner's obligation. The original export/journey remains RC39-bound. This is
not the real-provider gpt-6.2-sol parallel Work probe described in
specs/llm/executive.md.
"""
from __future__ import annotations

import argparse
from contextlib import closing
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys

HERE = Path(__file__).resolve().parent
BASELINE = HERE.parent / "systemd-prefix65-to201" / "receipts" / "baseline-2da55e5c"
SOURCE = "2da55e5c055614903922e43ead6c277839c1de60"
ARTIFACT_ID = 16071325040
ARTIFACT_RUN = 47840947541
FROZEN201_SHA256 = "8aef00f73747a2d05c5e998a9d99b6a162d59eee38bc7e4b359a8445980b1704"
SCHEMA65_SHA256 = "91f8fbc78024cae50142b3e9b3a9c7be30e7f700ccc8421e67556c108781293a"
SCHEMA65_SOURCE = "1055d42c5c28e146676c789e6ddc8fb6486ecba9"
FORMAT = "phoenix-synthetic-runtime-fixture-v1"
MARKER_FORMAT = "phoenix-disposable-synthetic-runtime-v1"
SEED_SQL_SHA256 = "9abe8f40788a0bd42349103457f8a4ee3d58fee90579977d21606b6d76e5bb92"
# Standalone DELETE-journal export in authenticated lifecycle artifact 16131654519.
SOURCE65_SHA256 = "b17ea67a296530ecb51818b04d98f79499a121abca2cc569a3bcd2bbb8494818"
SOURCE65_MANIFEST = HERE / "receipts" / "runtime-source-f8aa3c735" / "fixture-manifest.json"
# Digest recorded in baseline-2da55e5c/receipts.sha256 for the guest-validated DB metadata.
SOURCE201_MANIFEST = BASELINE / "candidate-metadata.json"
SOURCE201_MANIFEST_SHA256 = "b545fc53e6cf4eaa702fd7176153d9f78bb8c4006f38deb881d4d2959a563c2c"


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def digest(path: Path) -> str:
    h = hashlib.sha256()
    with Path(path).open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            h.update(block)
    return h.hexdigest()


def ledger(database: Path) -> list[list]:
    with closing(sqlite3.connect(Path(database).resolve().as_uri() + "?mode=ro", uri=True)) as db:
        return [list(row) for row in db.execute("SELECT version,name FROM _migrations ORDER BY version")]


def guest_guard():
    """Run the historical guest guard before any guest process is launched."""
    probe_path = HERE / "runtime_probe.py"
    sys.path.insert(0, str(HERE))
    spec = importlib.util.spec_from_file_location("runtime_guest_probe_guard", probe_path)
    probe = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = probe
    spec.loader.exec_module(probe)
    probe.guest_guard()


def approved_pins(binding_path: Path) -> tuple[str, dict, list[list], list[list]]:
    historical = json.loads((BASELINE / "candidate-build-manifest.json").read_text())
    pin = json.loads((BASELINE.parent / "lifecycle-550f4a833" / "test-only-binding.json").read_text())
    require(historical.get("build_identity", {}).get("git_sha") == SOURCE,
            "historical frozen201 source pin mismatch")
    require(pin.get("artifact_id") == ARTIFACT_ID and pin.get("artifact_run") == ARTIFACT_RUN,
            "historical frozen201 artifact pin mismatch")
    pin_line = (BASELINE / "candidate-sha256.txt").read_text().strip()
    require(pin_line == "CANDIDATE_SHA256=" + FROZEN201_SHA256,
            "archived frozen201 executable digest mismatch")
    identity_line = (BASELINE / "candidate-identity.txt").read_text().strip()
    require(identity_line == "CANDIDATE_IDENTITY={\"git_sha\": \"" + SOURCE + "\", \"version\": \"0.13.2-rc.38\"}",
            "archived frozen201 executable identity mismatch")
    guest_manifest = pin["guest_input_manifest"]
    schema65_release = guest_manifest["releases"]["phoenix_ide_old"]
    require(schema65_release.get("sha256") == SCHEMA65_SHA256
            and schema65_release.get("source_commit") == SCHEMA65_SOURCE,
            "archived schema65 release pin mismatch")
    expected65 = [[row["version"], row["name"]] for row in guest_manifest["database"]["ledger"]]
    source201_bytes = SOURCE201_MANIFEST.read_bytes()
    require(hashlib.sha256(source201_bytes).hexdigest() == SOURCE201_MANIFEST_SHA256,
            "archived frozen201 database metadata digest mismatch")
    source201 = json.loads(source201_bytes)
    require(source201.get("identity", {}).get("git_sha") == SOURCE
            and source201.get("binary_sha256") == FROZEN201_SHA256,
            "archived frozen201 database metadata source/binary mismatch")
    expected201 = source201["ledger"]
    require(expected201[-1] == [201, "conversation_access_plan"], "historical frozen201 ledger pin mismatch")
    binary_sha = FROZEN201_SHA256
    # Load/validate current approved target binding too; frozen201 is strictly the
    # fixture creator, never a substitute for the target candidate.
    sys.path.insert(0, str(HERE))
    import binding
    approved = binding.load(binding_path)
    require(approved["ledger"][:len(expected201)] == expected201,
            "approved target release ledger disagrees with historical frozen201 prefix")
    return binary_sha, approved, expected65, expected201


def private_write(path: Path, content: bytes):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, "wb") as stream:
        stream.write(content)
        stream.flush()
        os.fsync(stream.fileno())


def sqlite_backup(source: Path, destination: Path):
    require(not destination.exists(), "stable backup already exists")
    with closing(sqlite3.connect(source.resolve().as_uri() + "?mode=ro", uri=True)) as src:
        with closing(sqlite3.connect(destination)) as dst:
            src.backup(dst)
            dst.execute("PRAGMA journal_mode=DELETE")
            require(dst.execute("PRAGMA integrity_check").fetchone()[0] == "ok", "backup integrity failure")
            require(not dst.execute("PRAGMA foreign_key_check").fetchall(), "backup foreign-key failure")
    os.chmod(destination, 0o600)


def validate_seed(database: Path, plan: dict):
    """Check supported lifecycle table rows before emitting an integration receipt."""
    with closing(sqlite3.connect(Path(database).resolve().as_uri() + "?mode=ro", uri=True)) as db:
        db.row_factory = sqlite3.Row
        require(db.execute("PRAGMA integrity_check").fetchone()[0] == "ok", "fixture integrity failure")
        require(not db.execute("PRAGMA foreign_key_check").fetchall(), "fixture foreign-key failure")
        rows = db.execute("SELECT * FROM conversations WHERE id IN (?, ?, ?)",
                          (plan["spawning_parent"], plan["successor"], plan["child"])).fetchall()
        require(len(rows) == 3, "seed SQL must create parent, child and successor conversations")
        by_id = {row["id"]: row for row in rows}
        parent, successor, child = (by_id[plan[k]] for k in ("spawning_parent", "successor", "child"))
        require(parent["continued_in_conv_id"] == successor["id"]
                and parent["product_conversation_id"] == successor["product_conversation_id"]
                and child["product_conversation_id"] == parent["product_conversation_id"]
                and child["parent_conversation_id"] == parent["id"],
                "seed SQL did not establish the parent/child/successor handoff")
        prior = db.execute("SELECT * FROM sub_agent_runs WHERE run_id=?", (plan["prior_run"],)).fetchone()
        require(prior and prior["child_conversation_id"] == child["id"]
                and prior["terminal_cause"] == "submit_result"
                and prior["terminal_at_unix_micros"] is not None
                and prior["parent_accepted_at_unix_micros"] is not None,
                "seed SQL must use a completed, parent-accepted prior child run")
        messages = db.execute(
            "SELECT message_type, content FROM messages WHERE conversation_id=? ORDER BY sequence_id",
            (child["id"],),
        ).fetchall()
        try:
            assistant_blocks = json.loads(messages[-2]["content"])
            receipt = json.loads(messages[-1]["content"])
        except (IndexError, TypeError, json.JSONDecodeError):
            assistant_blocks, receipt = None, None
        call = assistant_blocks[0] if isinstance(assistant_blocks, list) and len(assistant_blocks) == 1 else None
        require(len(messages) >= 2 and messages[-2]["message_type"] == "agent"
                and messages[-1]["message_type"] == "tool"
                and isinstance(call, dict) and call.get("type") == "tool_use"
                and call.get("name") == "submit_result"
                and isinstance(call.get("id"), str)
                and call.get("input") == {"result": "Synthetic accepted child result marker."}
                and isinstance(receipt, dict)
                and receipt.get("tool_use_id") == call.get("id")
                and receipt.get("content") == "Sub-agent result recorded."
                and receipt.get("is_error") is False
                and json.loads(child["state"]) == {
                    "type": "completed", "result": call["input"]["result"]
                }, "seed SQL must prove submit_result call, receipt, and terminal outcome agree")
        # The successor-authority view is created by migration202. runtime_probe
        # validates that target-created view after migration.


def catalog_model(plan: dict) -> str:
    """Explicit deterministic Anthropic profile; never parallel Work evidence.

    Omitted catalog preserves the published RC39 route. A private plan may set
    catalog=current-main for Sonnet 5.5. GPT-6.2 Sol requires a separate real
    Responses provider probe (specs/llm/executive.md), not this Messages script.
    """
    catalog = plan.get("catalog", "rc39")
    require(isinstance(catalog, str) and catalog in ("rc39", "current-main"),
            "unsupported synthetic catalog")
    return "claude-sonnet-5-5" if catalog == "current-main" else "claude-sonnet-4-6"


def private_seed(plan: dict) -> bytes:
    """Render only SQL for a private stopped synthetic DB; no migration/receipt claim.

    Lifecycle SQL remains the pinned RC39 seed. Only its three exact model
    literals change. The private candidate owner must migrate and validate its
    own schema; the published binding/export is deliberately not reused.
    """
    require(plan.get("catalog") == "current-main", "private seed requires catalog=current-main")
    model = catalog_model(plan)
    payload = approved_seed(HERE / "runtime_fixture.sql")
    old = b"'claude-sonnet-4-6'"
    require(payload.count(old) == 3, "expected exactly three pinned fixture model literals")
    return payload.replace(old, ("'" + model + "'").encode())


def approved_seed(seed_sql: Path) -> bytes:
    payload = seed_sql.read_bytes()
    require(hashlib.sha256(payload).hexdigest() == SEED_SQL_SHA256,
            "seed SQL must match the exact checked-in runtime_fixture.sql")
    return payload


def approved_source65(source65: Path, expected65: list[list]):
    """Admit only the archived hosted synthetic export, not a caller's label.

    The historical row validators check selected migration outcomes, not the
    absence of private rows. The whole-file pin binds all rows and schema to the
    known hosted.fixtures export without interpreting or recreating its schema.
    Fresh exports need their own reviewed pin; their manifests are not authority.
    """
    archived = json.loads(SOURCE65_MANIFEST.read_text())
    manifest = json.loads((source65.parent / "manifest.json").read_text())
    require(not any(source65.with_name(source65.name + suffix).exists()
                    for suffix in ("-wal", "-shm", "-journal")),
            "source65 must be a standalone archived synthetic export without sidecars")
    require(manifest.get("format") == "phoenix-prefix65-guest-input-v1"
            and manifest.get("synthetic_fixture") is True, "synthetic source65 manifest required")
    require(archived["database"]["sha256"] == SOURCE65_SHA256
            and source65.name == "schema65.sqlite"
            and manifest.get("database", {}).get("file") == source65.name
            and manifest["database"].get("sha256") == SOURCE65_SHA256
            and digest(source65) == SOURCE65_SHA256,
            "source65 digest/ledger mismatch: exact archived synthetic export required")
    require(manifest.get("releases") == archived["releases"]
            and manifest.get("fixture_source_sha256") == archived["fixture_source_sha256"]
            and manifest.get("historical_registry_sha256") == archived["historical_registry_sha256"]
            and manifest["database"].get("ledger") == [dict(version=v, name=n) for v, n in expected65]
            and ledger(source65) == expected65,
            "source65 digest/ledger mismatch: staged synthetic provenance required")


def apply_seed(database: Path, sql: str):
    with closing(sqlite3.connect(database)) as db:
        db.execute("PRAGMA foreign_keys=ON")
        # The exact Rust-tested seed owns BEGIN/COMMIT for its deferred FK cycle.
        db.executescript(sql)
        require(not db.in_transaction, "approved fixture seed left an open transaction")


def export_fixture(source65: Path, binary: Path, data_dir: Path, plan_path: Path, seed_sql: Path, binding_path: Path):
    # Safety environment validation is intentionally first: no subprocess before it.
    guest_guard()
    source65, binary, data_dir, plan_path, seed_sql = map(Path, (source65, binary, data_dir, plan_path, seed_sql))
    require(data_dir.is_absolute() and data_dir == data_dir.resolve(), "canonical absolute data directory required")
    require(not data_dir.exists(), "isolated data directory must not already exist")
    source65 = source65.resolve(strict=True)
    binary = binary.resolve(strict=True)
    require(source65.is_file(), "synthetic schema65 source required")
    require(binary.is_file() and os.access(binary, os.X_OK), "frozen201 executable required")
    plan = json.loads(plan_path.read_text())
    require(catalog_model(plan) == "claude-sonnet-4-6",
            "published frozen201 export is RC39-only; use private-seed for current-main")
    keys = ("spawning_parent", "successor", "child", "prior_run", "instruction", "kickoff", "result", "call_id")
    require(all(isinstance(plan.get(k), str) and plan[k].strip() for k in keys), "incomplete synthetic runtime plan")
    require(len({plan[k] for k in ("spawning_parent", "successor", "child")}) == 3,
            "parent, successor and child IDs must be distinct")
    seed_bytes = approved_seed(seed_sql)
    sql = seed_bytes.decode("utf-8")
    seed_sha256 = hashlib.sha256(seed_bytes).hexdigest()
    expected_binary_sha, approved, expected65, expected201 = approved_pins(binding_path)
    actual_binary_sha = digest(binary)
    require(actual_binary_sha == expected_binary_sha,
            "binary is not exact frozen201 artifact; target candidate substitution forbidden")
    approved_source65(source65, expected65)

    data_dir.mkdir(mode=0o700, parents=False)
    os.chmod(data_dir, 0o700)
    database = data_dir / "runtime.sqlite"
    backup = data_dir / "runtime201-before-fixture-seed.sqlite"
    receipt = data_dir / "synthetic-fixture-receipt.json"
    marker = data_dir / ".phoenix-runtime-probe-isolated"
    environment = {"PATH": "/usr/sbin:/usr/bin:/sbin:/bin", "PHOENIX_DB_PATH": str(database),
                   "PHOENIX_DATA_DIR": str(data_dir), "HOME": str(data_dir / "home"),
                   "XDG_CONFIG_HOME": str(data_dir / "config"), "XDG_DATA_HOME": str(data_dir / "xdg-data")}
    for name in ("home", "config", "xdg-data"):
        (data_dir / name).mkdir(mode=0o700)
    sqlite_backup(source65, database)
    approved_source65(source65, expected65)
    argv = [str(binary), "--migrate-only"]
    process = subprocess.run(argv, cwd=data_dir, env=environment, check=False, timeout=180,
                              stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    private_write(data_dir / "frozen201-migrate.json", json.dumps({
        "argv": argv, "returncode": process.returncode,
        "stdout_hex": process.stdout.hex(), "stderr_hex": process.stderr.hex(),
    }, sort_keys=True).encode() + b"\n")
    require(process.returncode == 0, f"pinned frozen201 --migrate-only failed ({process.returncode})")
    actual_ledger = ledger(database)
    require(actual_ledger == expected201,
            "frozen201 did not produce its exact archived genuine migration ledger")
    with closing(sqlite3.connect(database)) as db:
        require(db.execute("PRAGMA integrity_check").fetchone()[0] == "ok", "frozen201 DB integrity failure")
        require(not db.execute("PRAGMA foreign_key_check").fetchall(), "frozen201 DB foreign-key failure")
    sqlite_backup(database, backup)
    before_ledger = ledger(database)
    apply_seed(database, sql)
    require(ledger(database) == before_ledger, "fixture seeding changed frozen201 migration ledger")
    os.chmod(database, 0o600)
    os.chmod(backup, 0o600)
    validate_seed(database, plan)

    plan_hash = hashlib.sha256(json.dumps(plan, sort_keys=True).encode()).hexdigest()
    receipt_doc = {
        "format": FORMAT, "synthetic_fixture": True,
        "data_dir": str(data_dir), "database": str(database), "plan_sha256": plan_hash,
        "fixture": {"kind": "subagent_successor_handoff", "seed_sql_sha256": seed_sha256,
                    "source_test": "crates/phoenix-db/src/migrations.rs::migration_202_preserves_201_runs_and_admits_successor_parent",
                    "lifecycle_test_source": "crates/phoenix-db/src/sub_agent_lifecycle.rs"},
        "genuine201": {"source_commit": SOURCE, "artifact_id": ARTIFACT_ID, "artifact_run": ARTIFACT_RUN,
                       "binary_sha256": actual_binary_sha, "database_sha256": digest(database),
                       "evidence": [str(BASELINE / "candidate-build-manifest.json"),
                                    str(SOURCE201_MANIFEST),
                                    str(BASELINE / "candidate-sha256.txt"),
                                    str(BASELINE / "candidate-semantic-report.txt")]},
        "ledger": actual_ledger,
        "backup": {"path": str(backup), "sha256": digest(backup), "ledger": before_ledger},
        "schema65": {"database_sha256": digest(source65), "ledger": expected65},
        "subprocess": {"frozen201": {"argv": argv, "returncode": process.returncode,
                                     "stdout_sha256": hashlib.sha256(process.stdout).hexdigest(),
                                     "stderr_sha256": hashlib.sha256(process.stderr).hexdigest()},
                       "cwd": str(data_dir)},
        "scope": "fixture export only; no candidate migration, server, provider, systemd, VM, or runtime-delivery claim",
    }
    private_write(receipt, json.dumps(receipt_doc, sort_keys=True, indent=2).encode() + b"\n")
    private_write(marker, json.dumps({"format": MARKER_FORMAT,
                                     "receipt_sha256": digest(receipt)}, sort_keys=True).encode() + b"\n")
    return receipt_doc


def main():
    if sys.argv[1:2] == ["private-seed"]:
        parser = argparse.ArgumentParser(description="Offline current-main deterministic Anthropic SQL only; no Sol Work qualification")
        parser.add_argument("command", choices=["private-seed"])
        parser.add_argument("--plan", required=True, type=Path)
        parser.add_argument("--output", required=True, type=Path)
        args = parser.parse_args()
        private_write(args.output, private_seed(json.loads(args.plan.read_text())))
        return
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source65", required=True, type=Path,
                        help="exact archived hosted schema65.sqlite beside manifest.json; fresh/self-labelled exports rejected")
    parser.add_argument("--binary", required=True, type=Path, help="exact pinned frozen201 executable; never candidate202")
    parser.add_argument("--data-dir", required=True, type=Path)
    parser.add_argument("--plan", required=True, type=Path)
    parser.add_argument("--seed-sql", required=True, type=Path,
                        help="benign SQL ported from the Rust migration/lifecycle DB tests")
    parser.add_argument("--binding", type=Path, default=HERE / "release-binding.json")
    args = parser.parse_args()
    print(json.dumps(export_fixture(args.source65, args.binary, args.data_dir, args.plan,
                                    args.seed_sql, args.binding), sort_keys=True))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, sqlite3.Error, subprocess.SubprocessError, RuntimeError) as error:
        raise SystemExit(f"runtime_guest: {error}")
