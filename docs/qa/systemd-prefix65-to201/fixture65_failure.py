"""Atomicity regression fixture for a failed schema-68 prefix migration."""

from __future__ import annotations

import sqlite3
import subprocess
from pathlib import Path
from typing import Any, Callable


VALID_REVIEW_ID = "fixture-review-pending-65"
MALFORMED_REVIEW_ID = "fixture-review-pending-zz-malformed-65"
MALFORMED_SCOPE_ID = "fixture-review-pending-scope-zz-65"
EXPECTED_FAILURE = (
    "migration 68 cannot decode pending commission review state for conversation "
    f"{MALFORMED_REVIEW_ID}"
)
REVIEW_IDS = (VALID_REVIEW_ID, MALFORMED_REVIEW_ID)


def _snapshot(path: Path) -> dict[str, Any]:
    with sqlite3.connect(path) as db:
        db.execute("PRAGMA foreign_keys=ON")
        violations = db.execute("PRAGMA foreign_key_check").fetchall()
        if violations:
            raise RuntimeError(f"migration-68 failure fixture has foreign-key violations: {violations[:10]!r}")
        states = db.execute(
            "SELECT id, state, state_kind FROM conversations "
            "WHERE id IN (?, ?) ORDER BY id",
            REVIEW_IDS,
        ).fetchall()
        messages = db.execute(
            "SELECT conversation_id, message_id, sequence_id, message_type, content, "
            "display_data, usage_data, created_at FROM messages "
            "WHERE conversation_id IN (?, ?) ORDER BY conversation_id, sequence_id, message_id",
            REVIEW_IDS,
        ).fetchall()
        ledger = db.execute("SELECT version, name FROM _migrations ORDER BY version").fetchall()
        settlement_schema = db.execute(
            "SELECT name FROM sqlite_schema WHERE type='table' "
            "AND name='conversation_recovery_settlements'"
        ).fetchall()
    if len(states) != 2 or {row[0] for row in states} != set(REVIEW_IDS):
        raise RuntimeError(f"expected both pending review conversations before/after migration: {states!r}")
    return {
        "states": states,
        "messages": messages,
        "ledger": ledger,
        "settlement_schema": settlement_schema,
    }


def _assert_failed_attempt_unchanged(before: dict[str, Any], after: dict[str, Any], attempt: int) -> None:
    versions = [version for version, _ in after["ledger"]]
    if versions != list(range(1, 68)):
        raise RuntimeError(
            f"attempt {attempt}: expected migration ledger exactly the prefix through 67, "
            f"got {after['ledger']!r}"
        )
    if before["states"] != after["states"]:
        raise RuntimeError(f"attempt {attempt}: pending review states changed on migration-68 failure")
    if before["messages"] != after["messages"]:
        raise RuntimeError(f"attempt {attempt}: review messages changed on migration-68 failure")
    if after["settlement_schema"]:
        raise RuntimeError(f"attempt {attempt}: failed migration 68 left settlement schema behind")


def _add_late_malformed_review(path: Path) -> None:
    with sqlite3.connect(path) as db:
        db.execute("PRAGMA foreign_keys=ON")
        source = db.execute(
            "SELECT state, state_kind, state_updated_at, created_at, updated_at "
            "FROM conversations WHERE id=?",
            (VALID_REVIEW_ID,),
        ).fetchone()
        if source is None:
            raise RuntimeError(f"genuine schema-65 fixture is missing {VALID_REVIEW_ID}")
        db.execute(
            "INSERT INTO work_scopes (id, authority_kind, created_at, updated_at) "
            "VALUES (?, 'work', ?, ?)",
            (MALFORMED_SCOPE_ID, source[3], source[4]),
        )
        db.execute(
            "INSERT INTO conversations "
            "(id, user_initiated, state, state_kind, state_updated_at, created_at, updated_at, work_scope_id) "
            "SELECT ?, user_initiated, json_set(state, '$.tool_use_id', 7), state_kind, "
            "state_updated_at, created_at, updated_at, ? FROM conversations WHERE id=?",
            (MALFORMED_REVIEW_ID, MALFORMED_SCOPE_ID, VALID_REVIEW_ID),
        )
        db.commit()
        violations = db.execute("PRAGMA foreign_key_check").fetchall()
        if violations:
            raise RuntimeError(f"malformed review seed has foreign-key violations: {violations[:10]!r}")


def run_failure_case(
    old_binary: Path | str,
    new_binary: Path | str,
    env: dict[str, str],
    root: Path | str,
    create_and_populate: Callable[[Path, Path | str, dict[str, str]], Any],
) -> dict[str, Any]:
    """Prove malformed late review state leaves migration 68 wholly unapplied.

    ``create_and_populate`` must create the genuine schema-65 database and its
    normal synthetic rows using the old binary. The callback owns historical
    setup; this fixture adds only the malformed pending-review row.
    """
    root_path = Path(root).resolve()
    home_path = Path(env["HOME"]).resolve()
    if not home_path.is_relative_to(root_path):
        raise RuntimeError(f"synthetic HOME must be contained by fixture root: {home_path}")
    db_path = Path(env["PHOENIX_DB_PATH"])
    create_and_populate(db_path, old_binary, env)
    _add_late_malformed_review(db_path)
    before = _snapshot(db_path)
    if [version for version, _ in before["ledger"]] != list(range(1, 66)):
        raise RuntimeError(f"old binary did not leave an exact schema-65 ledger: {before['ledger']!r}")

    attempts: list[dict[str, Any]] = []
    for attempt in (1, 2):
        result = subprocess.run(
            [str(new_binary), "--migrate-only"],
            env=env,
            cwd=home_path,
            text=True,
            capture_output=True,
            timeout=300,
            check=False,
        )
        output = result.stdout + result.stderr
        if result.returncode == 0:
            raise RuntimeError(f"attempt {attempt}: candidate unexpectedly succeeded with malformed state")
        if EXPECTED_FAILURE not in output:
            raise RuntimeError(
                f"attempt {attempt}: candidate failed for the wrong reason; expected {EXPECTED_FAILURE!r}, "
                f"output was {output[-4000:]!r}"
            )
        after = _snapshot(db_path)
        _assert_failed_attempt_unchanged(before, after, attempt)
        attempts.append({"returncode": result.returncode, "error": EXPECTED_FAILURE})

    return {
        "result": "passed",
        "failure": EXPECTED_FAILURE,
        "ledger_after_each_attempt": [version for version, _ in after["ledger"]][-3:],
        "review_conversations_unchanged": list(REVIEW_IDS),
        "attempts": attempts,
        "settlement_schema_absent": True,
    }


__all__ = ["run_failure_case"]
