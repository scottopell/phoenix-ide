#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.13"
# dependencies = []
# ///
"""Run authentic pinned release-binary schema65→201 fixtures, without a server."""

from __future__ import annotations

from contextlib import closing

import hashlib
import json
import os
import platform
import re
import shutil
import sqlite3
import subprocess
import tempfile
from datetime import UTC, datetime
from pathlib import Path

from fixture65 import populate_historical_rows, validate_historical_rows
from fixture65_close import populate as populate_close, validate as validate_close
from fixture65_failure import run_failure_case

OWNER_REPO = "scottopell/phoenix-ide"
OLD_TAG = "v0.12.0"
OLD_ASSET = "phoenix_ide-aarch64-apple-darwin"
OLD_SHA256 = "9e223c00b1a4a7f9a98e6b9ed650c07a79a04e511db457f8c70d7432e7ccec32"
OLD_SIZE = 28_331_520
LINUX_ASSET = "phoenix_ide-x86_64-unknown-linux-musl"
OLD_LINUX_SHA256 = "91f8fbc78024cae50142b3e9b3a9c7be30e7f700ccc8421e67556c108781293a"
OLD_LINUX_SIZE = 37_852_800
NEW_LINUX_SHA256 = "fe72904d95bbf61514070355b450a7b352708a4acd7897a8dea9ab989f8f39fc"
NEW_LINUX_SIZE = 51_259_760
OLD_COMMIT = "1055d42c5c28e146676c789e6ddc8fb6486ecba9"
OLD_IDENTITY = {"version": "0.12.0", "git_sha": "1055d42c5c28e146676c789e6ddc8fb6486ecba9"}
NEW_TAG = "v0.13.2-rc.38"
NEW_ASSET = "phoenix_ide-aarch64-apple-darwin"
NEW_SHA256 = "9fd1d08dabda1cdcc1bc7e4d058fb60cc6c1f3376d7aca83c24c2c290573b620"
NEW_SIZE = 59_688_608
NEW_COMMIT = "0518de34141f3e7184c96f896b36eca8670a3eab"
NEW_IDENTITY = {"version": "0.13.2-rc.38", "git_sha": "0518de34141f3e7184c96f896b36eca8670a3eab"}
MISSING_VERSIONS = {99, 154, 157}
EXPECTED_FIXTURE = {
    "conversation_id": "fixture-conversation-65",
    "message_id": "fixture-user-message-65",
    "scope_id": "fixture-work-scope-65",
    "content": '{"text":"Historical prefix-65 migration fixture"}',
    "title": "Prefix 65 conversation fixture",
}


def run(args: list[str], *, env: dict[str, str] | None = None, cwd: Path | None = None) -> str:
    result = subprocess.run(args, check=True, text=True, capture_output=True, env=env, cwd=cwd, timeout=300)
    return result.stdout.strip()


def isolated_env(root: Path, db_path: Path) -> dict[str, str]:
    home = root / "home"
    data = root / "data"
    state = root / "state"
    tmp = root / "tmp"
    config = home / ".config"
    local_data = home / ".local" / "share"
    for directory in (home, data, state, tmp, config, local_data):
        directory.mkdir(parents=True, exist_ok=True)
    # This allowlist is intentionally minimal. PhoenixRuntimeEnvironment::detect
    # resolves HOME/XDG/PHOENIX_* paths from these explicit fixture-only values.
    return {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": str(home),
        "XDG_CONFIG_HOME": str(config),
        "XDG_DATA_HOME": str(local_data),
        "PHOENIX_STATE_DIR": str(state),
        "PHOENIX_DATA_DIR": str(data),
        "PHOENIX_DB_PATH": str(db_path),
        "PHOENIX_TMP_DIR": str(tmp),
        "LANG": "C",
    }


def fetch_asset(
    tag: str, asset: str, destination: Path, expected_sha: str, expected_size: int
) -> dict[str, object]:
    destination.mkdir(parents=True, exist_ok=True)
    run(["gh", "release", "download", tag, "-R", OWNER_REPO, "-p", asset, "-D", str(destination)])
    binary = destination / asset
    actual_sha = hashlib.sha256(binary.read_bytes()).hexdigest()
    if actual_sha != expected_sha:
        raise RuntimeError(f"{tag} asset SHA256 mismatch: expected {expected_sha}, got {actual_sha}")
    if binary.stat().st_size != expected_size:
        raise RuntimeError(f"{tag} asset size mismatch: expected {expected_size}, got {binary.stat().st_size}")
    binary.chmod(0o700)
    return {"tag": tag, "asset": asset, "sha256": actual_sha, "size": binary.stat().st_size}


def assert_identity(binary: Path, env: dict[str, str], expected: dict[str, str]) -> str:
    identity_text = run([str(binary), "--build-identity"], env=env, cwd=Path(env["HOME"]))
    identity = json.loads(identity_text)
    admitted_shas = (OLD_COMMIT, "1055d42c5c28") if expected == OLD_IDENTITY else (NEW_COMMIT,)
    if identity.get("version") != expected["version"] or identity.get("git_sha") not in admitted_shas:
        raise RuntimeError(f"unexpected build identity: expected {expected}, got {identity}")
    return identity_text


def registry(commit: str, *, expected_tip: int | None = None) -> tuple[list[tuple[int, str]], str]:
    """Check an exact sequence; source candidates must explicitly pin a different tip."""
    historical_tip = {OLD_COMMIT: 65, NEW_COMMIT: 201}.get(commit)
    if expected_tip is None:
        expected_tip = historical_tip if historical_tip is not None else 201
    if historical_tip is not None and expected_tip != historical_tip:
        raise RuntimeError("expected tip differs from pinned historical registry")
    if type(expected_tip) is not int or (historical_tip is None and expected_tip not in (201, 202)):
        raise RuntimeError("source expected tip must be the fixed 201 or 202 contract")
    source = subprocess.run(
        ["git", "show", f"{commit}:crates/phoenix-db/src/migrations.rs"],
        cwd=Path(__file__).resolve().parents[3], check=True, capture_output=True, timeout=30,
    ).stdout
    digest = hashlib.sha256(source).hexdigest()
    if commit == NEW_COMMIT and digest != "2ba4569ccc530a2f610e28f2299c182779287fbfaee1c2f77193db2bc2ba3cf0":
        raise RuntimeError("candidate registry source digest mismatch")
    body = re.search(rb"const MIGRATIONS: &\[Migration\] = &\[(.*?)\n\];", source, re.S)
    if body is None:
        raise RuntimeError("missing concrete migration registry")
    entries = [(int(v), n.decode()) for v, n in re.findall(
        rb'version:\s*(\d+),\s*name:\s*"([^"]+)"', body[1]
    )]
    expected = [v for v in range(1, expected_tip + 1) if v not in MISSING_VERSIONS]
    if [v for v, _ in entries] != expected:
        raise RuntimeError(f"unexpected source registry versions (expected exact tip {expected_tip})")
    return entries, digest


def populate_fixture(db_path: Path, old_ledger: list[tuple[int, str]]) -> None:
    with sqlite3.connect(db_path) as db:
        db.execute("PRAGMA foreign_keys=ON")
        ledger = db.execute("SELECT version, name FROM _migrations ORDER BY version").fetchall()
        if ledger != old_ledger:
            raise RuntimeError(f"old binary did not create exact historical ledger: {ledger}")
        db.execute(
            "INSERT INTO work_scopes (id, authority_kind, created_at, updated_at) VALUES (?, 'work', ?, ?)",
            (EXPECTED_FIXTURE["scope_id"], "2025-01-01T00:00:00Z", "2025-01-01T00:00:00Z"),
        )
        db.execute(
            """INSERT INTO conversations
               (id, user_initiated, state_updated_at, created_at, updated_at, title, work_scope_id)
               VALUES (?, 1, ?, ?, ?, ?, ?)""",
            (
                EXPECTED_FIXTURE["conversation_id"],
                "2025-01-01T00:00:00Z",
                "2025-01-01T00:00:00Z",
                "2025-01-01T00:00:00Z",
                EXPECTED_FIXTURE["title"],
                EXPECTED_FIXTURE["scope_id"],
            ),
        )
        db.execute(
            """INSERT INTO messages
               (message_id, conversation_id, sequence_id, message_type, content, created_at)
               VALUES (?, ?, 1, 'user', ?, ?)""",
            (
                EXPECTED_FIXTURE["message_id"],
                EXPECTED_FIXTURE["conversation_id"],
                EXPECTED_FIXTURE["content"],
                "2025-01-01T00:00:01Z",
            ),
        )
        populate_historical_rows(db, EXPECTED_FIXTURE)
        populate_close(db)
        db.commit()


def validate_result(db_path: Path, expected_ledger: list[tuple[int, str]]) -> list[int]:
    with sqlite3.connect(db_path) as db:
        db.execute("PRAGMA foreign_keys=ON")
        ledger = db.execute("SELECT version, name FROM _migrations ORDER BY version").fetchall()
        versions = [v for v, _ in ledger]
        if ledger != expected_ledger:
            raise RuntimeError(f"unexpected complete migration ledger: {ledger}")
        if db.execute("PRAGMA integrity_check").fetchone() != ("ok",):
            raise RuntimeError("SQLite integrity_check failed")
        fk_errors = db.execute("PRAGMA foreign_key_check").fetchall()
        if fk_errors:
            raise RuntimeError(f"SQLite foreign_key_check failed: {fk_errors[:10]}")
        conv = db.execute(
            "SELECT id, title, work_scope_id FROM conversations WHERE id=?",
            (EXPECTED_FIXTURE["conversation_id"],),
        ).fetchone()
        if conv != (EXPECTED_FIXTURE["conversation_id"], EXPECTED_FIXTURE["title"], EXPECTED_FIXTURE["scope_id"]):
            raise RuntimeError(f"conversation fixture changed or disappeared: {conv!r}")
        message = db.execute(
            "SELECT message_id, conversation_id, content FROM messages WHERE message_id=?",
            (EXPECTED_FIXTURE["message_id"],),
        ).fetchone()
        if message != (
            EXPECTED_FIXTURE["message_id"],
            EXPECTED_FIXTURE["conversation_id"],
            EXPECTED_FIXTURE["content"],
        ):
            raise RuntimeError(f"message fixture changed or disappeared: {message!r}")
        scope = db.execute("SELECT id, authority_kind FROM work_scopes WHERE id=?", (EXPECTED_FIXTURE["scope_id"],)).fetchone()
        if scope != (EXPECTED_FIXTURE["scope_id"], "work"):
            raise RuntimeError(f"work-scope fixture changed or disappeared: {scope!r}")
        validate_historical_rows(db)
        validate_close(db)
        return versions


def export_guest_input(
    destination: Path, old_binary: Path, new_binary: Path, db_path: Path,
    old_ledger: list[tuple[int, str]], old_identity: str, new_identity: str,
) -> None:
    """Export only pinned Linux executables and a synthetic pre-migration snapshot."""
    if (platform.system(), platform.machine()) != ("Linux", "x86_64"):
        raise RuntimeError("Guest input export requires a native Linux x86_64 host")
    if destination.is_symlink():
        raise RuntimeError("Guest input destination must not be a symlink")
    if destination.exists():
        if not destination.is_dir() or any(destination.iterdir()):
            raise RuntimeError("Guest input destination must be a new or empty directory")
    else:
        destination.mkdir(mode=0o700, parents=True)
    destination.chmod(0o700)
    releases = {}
    for name, binary, sha, size, tag, expected, identity_text in (
        ("phoenix_ide_old", old_binary, OLD_LINUX_SHA256, OLD_LINUX_SIZE, OLD_TAG, OLD_IDENTITY, old_identity),
        ("phoenix_ide_rc38", new_binary, NEW_LINUX_SHA256, NEW_LINUX_SIZE, NEW_TAG, NEW_IDENTITY, new_identity),
    ):
        payload = binary.read_bytes()
        if hashlib.sha256(payload).hexdigest() != sha or len(payload) != size:
            raise RuntimeError(f"Guest input binary pin mismatch: {name}")
        identity = json.loads(identity_text)
        admitted = (OLD_COMMIT, OLD_COMMIT[:12]) if expected == OLD_IDENTITY else (NEW_COMMIT,)
        if identity.get("version") != expected["version"] or identity.get("git_sha") not in admitted:
            raise RuntimeError(f"Guest input identity mismatch: {name}")
        releases[name] = {
            "tag": tag, "asset": LINUX_ASSET, "sha256": sha, "size": size,
            "build_identity": {key: identity[key] for key in ("version", "git_sha")},
            "source_commit": expected["git_sha"],
        }
    snapshot = destination / "schema65.sqlite"
    with closing(sqlite3.connect(f"{db_path.resolve().as_uri()}?mode=ro", uri=True)) as source:
        ledger = source.execute("SELECT version, name FROM _migrations ORDER BY version").fetchall()
        if ledger != old_ledger or [v for v, _ in ledger] != list(range(1, 66)):
            raise RuntimeError("Guest input requires the exact schema-65 ledger")
        if not source.execute("SELECT 1 FROM conversations WHERE id=?", (EXPECTED_FIXTURE["conversation_id"],)).fetchone():
            raise RuntimeError("Guest input requires the populated synthetic fixture")
        with closing(sqlite3.connect(snapshot)) as target:
            source.backup(target)
    snapshot.chmod(0o600)
    for name, binary in (("phoenix_ide_old", old_binary), ("phoenix_ide_rc38", new_binary)):
        shutil.copyfile(binary, destination / name)
        (destination / name).chmod(0o700)
    manifest = {
        "format": "phoenix-prefix65-guest-input-v1",
        "host": {"system": "Linux", "machine": "x86_64"},
        "synthetic_fixture": True,
        "source_commit": run(["git", "rev-parse", "HEAD"], cwd=Path(__file__).resolve().parents[3]),
        "releases": releases,
        "database": {"file": snapshot.name, "sha256": hashlib.sha256(snapshot.read_bytes()).hexdigest(),
                     "ledger": [{"version": v, "name": n} for v, n in ledger]},
        "fixture_source_sha256": {
            name: hashlib.sha256(Path(__file__).with_name(name).read_bytes()).hexdigest()
            for name in ("rehearse.py", "fixture65.py", "fixture65_close.py", "fixture65_failure.py")
        },
    }
    manifest_path = destination / "manifest.json"
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n")
    manifest_path.chmod(0o600)


def main() -> None:
    host = (platform.system(), platform.machine())
    guest_input = os.environ.get("PHOENIX_PREFIX65_GUEST_INPUT")
    if guest_input is not None and (not guest_input or host != ("Linux", "x86_64")):
        raise SystemExit("PHOENIX_PREFIX65_GUEST_INPUT requires a nonempty path and native Linux x86_64")
    if host == ("Darwin", "arm64"):
        old_asset, old_sha, old_size = OLD_ASSET, OLD_SHA256, OLD_SIZE
        new_asset, new_sha, new_size = NEW_ASSET, NEW_SHA256, NEW_SIZE
    elif host == ("Linux", "x86_64"):
        old_asset, old_sha, old_size = LINUX_ASSET, OLD_LINUX_SHA256, OLD_LINUX_SIZE
        new_asset, new_sha, new_size = LINUX_ASSET, NEW_LINUX_SHA256, NEW_LINUX_SIZE
    else:
        raise SystemExit(f"Unsupported fixture host: {host}; no emulation or asset substitution is admitted.")
    gh = shutil.which("gh")
    if not gh:
        raise SystemExit("GitHub CLI (gh) is required and must be authenticated.")
    with tempfile.TemporaryDirectory(prefix="phoenix-prefix65-") as tmp:
        root = Path(tmp)
        downloads = root / "downloads"
        old_record = fetch_asset(OLD_TAG, old_asset, downloads / "old", old_sha, old_size)
        new_record = fetch_asset(NEW_TAG, new_asset, downloads / "new", new_sha, new_size)
        old_binary = downloads / "old" / old_asset
        new_binary = downloads / "new" / new_asset
        db_path = root / "state" / "fixture.db"
        env = isolated_env(root / "environment", db_path)
        old_identity = assert_identity(old_binary, env, OLD_IDENTITY)
        old_ledger, old_registry_sha = registry(OLD_COMMIT)
        new_ledger, new_registry_sha = registry(NEW_COMMIT)
        if old_ledger != new_ledger[:65]:
            raise RuntimeError("historical ledger does not equal candidate prefix")
        run([str(old_binary), "--migrate-only"], env=env, cwd=root)
        populate_fixture(db_path, old_ledger)
        prefix_rows = len(old_ledger)
        before_sha = hashlib.sha256(db_path.read_bytes()).hexdigest()
        new_identity = assert_identity(new_binary, env, NEW_IDENTITY)
        if guest_input is not None:
            export_guest_input(Path(guest_input), old_binary, new_binary, db_path, old_ledger, old_identity, new_identity)
        run([str(new_binary), "--migrate-only"], env=env, cwd=root)
        versions = validate_result(db_path, new_ledger)
        migrated_sha = hashlib.sha256(db_path.read_bytes()).hexdigest()
        failure_env = isolated_env(root / "failure-environment", root / "failure-state" / "fixture.db")

        def create_failure_database(path, binary, environment):
            run([str(binary), "--migrate-only"], env=environment, cwd=root)
            populate_fixture(path, old_ledger)

        failure_case = run_failure_case(old_binary, new_binary, failure_env, root, create_failure_database)
        evidence = {
            "result": "passed",
            "created_at_utc": datetime.now(UTC).isoformat(),
            "host": {"system": platform.system(), "machine": platform.machine()},
            "old_release": old_record,
            "old_build_identity": json.loads(old_identity),
            "old_full_git_commit_pinned_by_asset": OLD_COMMIT,
            "old_prefix_version_count_with_rows": prefix_rows,
            "old_registry_source_sha256": old_registry_sha,
            "current_registry_source_sha256": new_registry_sha,
            "complete_version_name_ledger_verified": True,
            "seeded_database_sha256": before_sha,
            "migrated_database_sha256": migrated_sha,
            "current_release": new_record,
            "current_build_identity": json.loads(new_identity),
            "current_expected_git_commit": NEW_COMMIT,
            "current_ledger_versions": len(versions),
            "missing_migration_versions": sorted(MISSING_VERSIONS),
            "sqlite_integrity_check": "ok",
            "sqlite_foreign_key_check": "ok",
            "migration68_failure_atomicity": failure_case,
            "semantic_rows": "conversation, work scope, ordered messages, four fork-proposal lifecycle states with pending intentionally dismissed197, pending commission-review state retired68 with linked terminal transcript and unique settlement69, pending and needs-repair Close with actual inspection, sealed inventory, residual worktree and retired browser retired196; open roots/scopes/paths preserved and missing-worktree identities reconciled to NULL",
            "fixture_source_sha256": {
                name: hashlib.sha256(Path(__file__).with_name(name).read_bytes()).hexdigest()
                for name in ("rehearse.py", "fixture65.py", "fixture65_close.py", "fixture65_failure.py")
            },
            "qualification_commit": run(["git", "rev-parse", "HEAD"], cwd=Path(__file__).resolve().parents[3]),
            "migration_only": True,
            "scope_note": "Authentic native release binaries, migration-only synthetic fixtures; no systemd, service/socket fencing, or reboot qualification.",
        }
        output = Path(os.environ.get("PHOENIX_PREFIX65_EVIDENCE", Path(__file__).with_name("evidence.json")))
        output.write_text(json.dumps(evidence, indent=2) + "\n")
        print(json.dumps(evidence, indent=2))


if __name__ == "__main__":
    main()
