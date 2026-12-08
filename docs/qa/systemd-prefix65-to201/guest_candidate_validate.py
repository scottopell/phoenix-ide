#!/usr/bin/env python3
"""Host metadata reduction and offline, Python 3.10-compatible guest validation."""
from __future__ import annotations

import argparse
import base64
from contextlib import closing
import hashlib
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess

ASSET = "phoenix_ide-x86_64-unknown-linux-musl"
TARGET = "x86_64-unknown-linux-musl"
REPORT_SCOPE = ("masked qemu64 migrate-only; repeat compares validated ledger/integrity/fixture semantics, "
                "not all-table byte equality; no server startup or protected lifecycle claim")
REPORT_PREFIX = b"CANDIDATE_SEMANTIC_REPORT_V1="
MAX_REPORT_BYTES = 128 * 1024


def reject_json_constant(value: str) -> None:
    raise ValueError("nonfinite JSON constant: " + value)


def load_json(payload: str | bytes):
    return json.loads(payload, parse_constant=reject_json_constant)


def valid_identity(value) -> bool:
    return (type(value) is dict and value.keys() == {"version", "git_sha"}
            and type(value["version"]) is str and bool(value["version"])
            and type(value["git_sha"]) is str
            and re.fullmatch(r"[0-9a-f]{40}", value["git_sha"]) is not None)


def encode_report(report: dict) -> bytes:
    payload = json.dumps(report, sort_keys=True, allow_nan=False, separators=(",", ":")).encode("utf-8")
    require(len(payload) <= MAX_REPORT_BYTES, "semantic report exceeds bound")
    return (REPORT_PREFIX + str(len(payload)).encode("ascii") + b":"
            + hashlib.sha256(payload).hexdigest().encode("ascii") + b":"
            + base64.b64encode(payload) + b"\n")


def export_report(receipt: Path, metadata_path: Path, output: Path) -> None:
    # The isolated virtio port has one writer; console chatter is never parsed here.
    with receipt.open("rb") as stream:
        frame = stream.read(2 * MAX_REPORT_BYTES + 1)
    match = re.fullmatch(REPORT_PREFIX + rb"([1-9][0-9]{0,5}):([0-9a-f]{64}):([A-Za-z0-9+/=]+)\n", frame)
    require(match is not None, "missing, truncated or malformed semantic report frame")
    size, expected_hash, encoded = match.groups()
    require(int(size) <= MAX_REPORT_BYTES, "semantic report exceeds bound")
    payload = base64.b64decode(encoded, validate=True)
    require(len(payload) == int(size), "semantic report length mismatch")
    require(hashlib.sha256(payload).hexdigest().encode("ascii") == expected_hash,
            "semantic report hash mismatch")
    require(base64.b64encode(payload) == encoded, "noncanonical semantic report encoding")
    report = load_json(payload)
    metadata = load_json(metadata_path.read_text())
    expected = {
        "complete_ledger": metadata["ledger"], "integrity_check": "ok", "foreign_key_check": [],
        "ordinary_fixture_rows": "verified", "historical_rows": "verified", "close_rows": "verified",
        "identity": metadata["identity"], "binary_sha256": metadata["binary_sha256"],
        "registry_source_sha256": metadata["registry_source_sha256"], "scope": REPORT_SCOPE,
        "second_migration_exit": 0, "second_semantic_comparison": "unchanged",
    }
    require(type(report) is dict and report.keys() == expected.keys(), "semantic report schema mismatch")
    require(valid_identity(report["identity"]) and valid_identity(metadata["identity"]),
            "semantic report identity schema mismatch")
    # JSON comparison distinguishes booleans from integers in the complete ledger.
    for key, value in expected.items():
        require(json.dumps(report[key], sort_keys=True, allow_nan=False)
                == json.dumps(value, sort_keys=True, allow_nan=False),
                "semantic report mismatch: " + key)
    require(encode_report(report) == frame, "noncanonical semantic report JSON")
    output.write_text("CANDIDATE_SEMANTIC_REPORT=" + json.dumps(report, sort_keys=True, allow_nan=False) + "\n")


def require(condition: bool, message: str) -> None:
    if not condition:
        raise RuntimeError(message)


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        value = hashlib.sha256()
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            value.update(chunk)
    return value.hexdigest()


def prepare(candidate: Path, inputs: Path, output: Path, *, expected_tip: int = 201) -> None:
    require(type(expected_tip) is int and expected_tip in (201, 202),
            "expected tip must be the fixed 201 or 202 contract")
    # rehearse uses datetime.UTC; import it only on the host, never in the guest.
    import rehearse

    root = Path(__file__).resolve().parents[3]
    def source(path: str) -> str:
        return subprocess.check_output(["git", "show", "HEAD:" + path], cwd=root, text=True)

    head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip()
    require(re.fullmatch(r"[0-9a-f]{40}", head) is not None, "checkout HEAD is not a full SHA")
    manifest = load_json((candidate / "manifest.json").read_text())
    version = re.search(r'^version\s*=\s*"([^"]+)"', source("crates/phoenix-ide/Cargo.toml"), re.M)
    require(version is not None, "missing source package version")
    identity = {"version": version[1], "git_sha": head}
    require(manifest["source_sha"] == head, "candidate source_sha differs from checkout HEAD")
    require(manifest["source_clean"] is True, "candidate source was not clean")
    require(manifest["target"] == TARGET, "candidate target mismatch")
    require(valid_identity(manifest["build_identity"]) and manifest["build_identity"] == identity,
            "candidate identity differs from full source SHA/version")
    binary_hash = digest(candidate / ASSET)
    require(binary_hash == manifest["sha256"][ASSET], "candidate binary hash mismatch")
    ledger, registry_hash = rehearse.registry("HEAD", expected_tip=expected_tip)
    require([v for v, _ in ledger] == [v for v in range(1, expected_tip + 1) if v not in {99, 154, 157}],
            "candidate registry exceeds the admitted migration interval")
    exported = load_json((inputs / "manifest.json").read_text())
    require(exported["format"] == "phoenix-prefix65-guest-input-v1" and exported["synthetic_fixture"] is True,
            "expected exported synthetic guest input")
    require(exported["database"]["file"] == "schema65.sqlite", "unexpected input database filename")
    require(exported["database"]["sha256"] == digest(inputs / "schema65.sqlite"), "exported database hash mismatch")
    prefix = ledger[:65]
    require(exported["database"]["ledger"] == [{"version": v, "name": n} for v, n in prefix],
            "input manifest is not the exact schema-65 prefix")
    with closing(sqlite3.connect("file:" + str(inputs / "schema65.sqlite") + "?mode=ro", uri=True)) as db:
        require(db.execute("SELECT version, name FROM _migrations ORDER BY version").fetchall() == prefix,
                "input database is not the exact schema-65 prefix")
    output.write_text(json.dumps({
        "identity": identity, "target": TARGET, "binary_sha256": binary_hash,
        "registry_source_sha256": registry_hash, "ledger": ledger,
        "database_sha256": exported["database"]["sha256"],
        "fixture": rehearse.EXPECTED_FIXTURE,
    }, sort_keys=True, allow_nan=False) + "\n")


def validate(db_path: Path, metadata: dict) -> dict:
    from fixture65 import validate_historical_rows
    from fixture65_close import validate as validate_close

    with closing(sqlite3.connect("file:" + str(db_path) + "?mode=ro", uri=True)) as db:
        db.execute("PRAGMA foreign_keys=ON")
        ledger = db.execute("SELECT version, name FROM _migrations ORDER BY version").fetchall()
        require(ledger == [tuple(row) for row in metadata["ledger"]], "complete ledger mismatch")
        require(db.execute("PRAGMA integrity_check").fetchall() == [("ok",)], "integrity_check failed")
        require(db.execute("PRAGMA foreign_key_check").fetchall() == [], "foreign_key_check failed")
        fixture = metadata["fixture"]
        checks = [
            ("SELECT id, title, work_scope_id FROM conversations WHERE id=?", fixture["conversation_id"],
             (fixture["conversation_id"], fixture["title"], fixture["scope_id"])),
            ("SELECT message_id, conversation_id, content FROM messages WHERE message_id=?", fixture["message_id"],
             (fixture["message_id"], fixture["conversation_id"], fixture["content"])),
            ("SELECT id, authority_kind FROM work_scopes WHERE id=?", fixture["scope_id"],
             (fixture["scope_id"], "work")),
        ]
        for query, key, expected in checks:
            require(db.execute(query, (key,)).fetchall() == [expected], "ordinary fixture row mismatch: " + key)
        validate_historical_rows(db)
        validate_close(db)
    return {"complete_ledger": ledger, "integrity_check": "ok", "foreign_key_check": [],
            "ordinary_fixture_rows": "verified", "historical_rows": "verified", "close_rows": "verified"}


def guest(metadata_path: Path, db_path: Path, *, report_output: Path | None = None) -> None:
    metadata = load_json(metadata_path.read_text())
    binary = metadata_path.parent / ASSET
    require(valid_identity(metadata["identity"]), "guest candidate metadata identity schema mismatch")
    require(metadata["target"] == TARGET, "guest target metadata mismatch")
    require(digest(binary) == metadata["binary_sha256"], "guest candidate hash mismatch")
    require(digest(db_path) == metadata["database_sha256"], "guest fresh database hash mismatch")
    result = subprocess.run([str(binary), "--build-identity"], check=True, capture_output=True, text=True, timeout=30)
    identity = load_json(result.stdout)
    require(valid_identity(identity) and identity == metadata["identity"], "guest candidate identity mismatch")
    print("CANDIDATE_IDENTITY=" + json.dumps(identity, sort_keys=True, allow_nan=False), flush=True)
    print("CANDIDATE_SHA256=" + metadata["binary_sha256"], flush=True)
    # Inherited environment is already an env -i allowlist from guest-probe.sh.
    require(os.environ["PHOENIX_DB_PATH"] == str(db_path), "candidate database environment mismatch")
    result = subprocess.run([str(binary), "--migrate-only"], check=False, timeout=180)
    print("candidate_migration_exit=" + str(result.returncode), flush=True)
    require(result.returncode == 0, "candidate migrate-only did not actually exit zero")
    report = validate(db_path, metadata)
    result = subprocess.run([str(binary), "--migrate-only"], check=False, timeout=180)
    print("candidate_second_migration_exit=" + str(result.returncode), flush=True)
    require(result.returncode == 0, "candidate second migrate-only did not actually exit zero")
    repeated = validate(db_path, metadata)
    require(json.dumps(repeated, sort_keys=True, allow_nan=False) == json.dumps(report, sort_keys=True, allow_nan=False),
            "candidate second migration semantic report changed")
    report = {**report, "identity": identity, "binary_sha256": metadata["binary_sha256"],
              "registry_source_sha256": metadata["registry_source_sha256"], "scope": REPORT_SCOPE,
              "second_migration_exit": result.returncode, "second_semantic_comparison": "unchanged"}
    if report_output is not None:
        with report_output.open("wb") as stream:
            stream.write(encode_report(report))
            stream.flush()
    print("CANDIDATE_SEMANTIC_REPORT=" + json.dumps(report, sort_keys=True, allow_nan=False), flush=True)
    print("BASELINE_CANDIDATE_MIGRATION=VERIFIED", flush=True)


def main(argv: list[str] | None = None) -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    host = commands.add_parser("prepare")
    host.add_argument("candidate", type=Path)
    host.add_argument("inputs", type=Path)
    host.add_argument("output", type=Path)
    host.add_argument("--expected-tip", type=int, choices=(201, 202), default=201)
    probe = commands.add_parser("guest")
    probe.add_argument("metadata", type=Path)
    probe.add_argument("database", type=Path)
    probe.add_argument("--report-output", type=Path)
    export = commands.add_parser("export-report")
    export.add_argument("receipt", type=Path)
    export.add_argument("metadata", type=Path)
    export.add_argument("output", type=Path)
    args = parser.parse_args(argv)
    if args.command == "prepare":
        prepare(args.candidate.resolve(), args.inputs.resolve(), args.output.resolve(),
                expected_tip=args.expected_tip)
    elif args.command == "guest":
        guest(args.metadata, args.database, report_output=args.report_output)
    else:
        export_report(args.receipt, args.metadata, args.output)


if __name__ == "__main__":
    main()
