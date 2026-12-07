"""Bounded, constraint-valid pending Close fixture for historical schema 65.

This covers an admitted obligation and its captured root/member/scope rows. It
is not a retirement-resource or leftover-logging fixture.
"""

from __future__ import annotations

import sqlite3


ATTEMPT_ID = "fixture-close-attempt-65"
ROOT_CONVERSATION_ID = "fixture-conversation-65"
SCOPE_ID = "fixture-work-scope-65"
EXPECTED_CHECKS = (
    "schema-65 pending obligation, root member, and scope snapshot are present with valid foreign keys",
    "migration 196 removes close-obligation/resource tables",
    "the fixture conversation and its work scope survive the full migration chain",
)
REPORT = {
    "coverage": "One admitted pending obligation with its root/member/work-scope relationships.",
    "not_covered": (
        "No retirement resource, inspection, inventory, quarantine, residual outcome, or leftover log is "
        "seeded or asserted. Resource inserts require an authorized retirement/repair obligation, an "
        "active inspection snapshot, a sealed inventory, and matching expected-resource evidence."
    ),
}


def populate(db: sqlite3.Connection) -> None:
    """Seed one pending schema-65 obligation and its captured topology."""
    db.execute("PRAGMA foreign_keys=ON")
    scope = db.execute(
        "SELECT work_scope_id FROM conversations WHERE id = ?",
        (ROOT_CONVERSATION_ID,),
    ).fetchone()
    if scope != (SCOPE_ID,):
        raise RuntimeError(f"schema-65 Close fixture requires its historical root/scope: {scope!r}")
    now = "2025-01-01T00:00:00Z"
    db.execute(
        "INSERT INTO close_obligations "
        "(chronology_ordinal, attempt_id, root_conversation_id, phase, created_at, updated_at) "
        "VALUES (-1, ?, ?, 'awaiting_blocker_resolution', ?, ?)",
        (ATTEMPT_ID, ROOT_CONVERSATION_ID, now, now),
    )
    db.execute(
        "INSERT INTO close_attempt_members "
        "(attempt_id, conversation_id, member_role, continuation_ordinal, "
        "captured_state_kind, captured_runtime_role, captured_work_scope_id, captured_at) "
        "VALUES (?, ?, 'root_latest', 0, 'idle', 'user', ?, ?)",
        (ATTEMPT_ID, ROOT_CONVERSATION_ID, SCOPE_ID, now),
    )
    db.execute(
        "INSERT INTO close_attempt_scopes (attempt_id, scope, captured_at) VALUES (?, ?, ?)",
        (ATTEMPT_ID, SCOPE_ID, now),
    )
    _validate_seed(db)


def _validate_seed(db: sqlite3.Connection) -> None:
    obligation = db.execute(
        "SELECT chronology_ordinal, root_conversation_id, phase, topology_sealed "
        "FROM close_obligations WHERE attempt_id = ?",
        (ATTEMPT_ID,),
    ).fetchone()
    if obligation != (-1, ROOT_CONVERSATION_ID, "awaiting_blocker_resolution", 0):
        raise RuntimeError(f"unexpected schema-65 pending obligation: {obligation!r}")
    member = db.execute(
        "SELECT conversation_id, member_role, continuation_ordinal, captured_state_kind, "
        "captured_runtime_role, captured_work_scope_id FROM close_attempt_members "
        "WHERE attempt_id = ?",
        (ATTEMPT_ID,),
    ).fetchall()
    expected_member = [(ROOT_CONVERSATION_ID, "root_latest", 0, "idle", "user", SCOPE_ID)]
    if member != expected_member:
        raise RuntimeError(f"unexpected schema-65 captured member: {member!r}")
    scopes = db.execute(
        "SELECT scope FROM close_attempt_scopes WHERE attempt_id = ?",
        (ATTEMPT_ID,),
    ).fetchall()
    if scopes != [(SCOPE_ID,)]:
        raise RuntimeError(f"unexpected schema-65 captured scope: {scopes!r}")
    fk_errors = db.execute("PRAGMA foreign_key_check").fetchall()
    if fk_errors:
        raise RuntimeError(f"schema-65 Close fixture has foreign-key violations: {fk_errors[:10]!r}")


def validate(db: sqlite3.Connection) -> None:
    """Assert Close storage retirement and preservation of the fixture root/scope."""
    db.execute("PRAGMA foreign_keys=ON")
    retired_tables = db.execute(
        "SELECT name FROM sqlite_schema WHERE type='table' AND name IN "
        "('close_obligations', 'close_attempt_members', 'close_attempt_scopes', "
        "'close_retirement_resources') ORDER BY name"
    ).fetchall()
    if retired_tables:
        raise RuntimeError(f"migration 196 left Close tables behind: {retired_tables!r}")
    root = db.execute(
        "SELECT id, work_scope_id FROM conversations WHERE id = ?",
        (ROOT_CONVERSATION_ID,),
    ).fetchone()
    if root != (ROOT_CONVERSATION_ID, SCOPE_ID):
        raise RuntimeError(f"Close fixture root conversation/scope was not preserved: {root!r}")
    scope = db.execute(
        "SELECT id, authority_kind FROM work_scopes WHERE id = ?",
        (SCOPE_ID,),
    ).fetchone()
    if scope != (SCOPE_ID, "work"):
        raise RuntimeError(f"Close fixture work scope was not preserved: {scope!r}")
    fk_errors = db.execute("PRAGMA foreign_key_check").fetchall()
    if fk_errors:
        raise RuntimeError(f"post-migration fixture has foreign-key violations: {fk_errors[:10]!r}")


__all__ = ["EXPECTED_CHECKS", "REPORT", "populate", "validate"]
