"""Constraint-valid pending and needs-repair Close fixtures for historical schema 65."""

from __future__ import annotations

import sqlite3


ATTEMPT_ID = "fixture-close-attempt-65"
ROOT_CONVERSATION_ID = "fixture-conversation-65"
SCOPE_ID = "fixture-work-scope-65"
RESOURCE_ATTEMPT_ID = "fixture-resource-attempt-65"
RESOURCE_ROOT_ID = "fixture-resource-root-65"
RESOURCE_SCOPE_ID = "fixture-resource-scope-65"
WORKTREE_ID = "fixture-worktree-65"
WORKTREE_FINGERPRINT = "fixture-worktree-fingerprint-65"
WORKTREE_PATH = "/fixture65/retained-worktree"
BROWSER_ID = "fixture-browser-session-65"
NOW = "2025-01-01T00:00:00Z"
EXPECTED_CHECKS = (
    "schema-65 pending obligation, root member, and scope snapshot are present with valid foreign keys",
    "schema-65 needs-repair obligation joins exact allocated worktree capture, inspection, aggregate, sealed inventory and resource proofs",
    "migration 196 removes all Close relations, including residual and retired resource evidence",
    "both fixture conversations and scopes survive open with paths intact; postmigration reconciliation clears the missing synthetic worktree identity",
)
REPORT = {
    "coverage": "Pending Close plus an isolated allocated-worktree needs-repair Close with a residual worktree and a retired browser negative control.",
    "not_covered": "No quarantine/admin fixture: those tables postdate schema 65. No filesystem resource is created or removed.",
    "identity_reconciliation": "After migrations, open_database_with_migrations calls reconcile_worktree_identities. The deliberately nonexistent synthetic path cannot establish filesystem continuity, so its historical ID/fingerprint must become NULL (REQ-PROJ-028a); root, scope and path remain open and unchanged. This is separate from migration 196 Close retirement, not resource cleanup.",
    "logging": "Not observable: migrate-only installs no tracing subscriber. Database retirement is asserted separately; no leftover-log claim is made.",
}


def _aggregate(db: sqlite3.Connection) -> tuple[str, str]:
    return tuple(db.execute(
        "SELECT 'v1' || GROUP_CONCAT(LENGTH(CAST(scope AS BLOB)) || ':' || scope || "
        "LENGTH(CAST(generation AS BLOB)) || ':' || generation, ''), "
        "'v1' || GROUP_CONCAT(LENGTH(CAST(scope AS BLOB)) || ':' || scope || "
        "LENGTH(CAST(fingerprint AS BLOB)) || ':' || fingerprint, '') "
        "FROM (SELECT scope, generation, fingerprint FROM close_retirement_inspections "
        "WHERE attempt_id = ? ORDER BY scope)", (RESOURCE_ATTEMPT_ID,),
    ).fetchone())


def _populate_resources(db: sqlite3.Connection) -> None:
    db.execute(
        "INSERT INTO work_scopes (id, authority_kind, environment_kind, cwd, worktree_path, "
        "worktree_id, worktree_fingerprint, created_at, updated_at) "
        "VALUES (?, 'work', 'allocated_worktree', ?, ?, ?, ?, ?, ?)",
        (RESOURCE_SCOPE_ID, WORKTREE_PATH, WORKTREE_PATH, WORKTREE_ID, WORKTREE_FINGERPRINT, NOW, NOW),
    )
    db.execute(
        "INSERT INTO conversations (id, user_initiated, state, state_kind, state_updated_at, "
        "created_at, updated_at, work_scope_id) VALUES (?, 1, ?, 'idle', ?, ?, ?, ?)",
        (RESOURCE_ROOT_ID, '{"type":"idle"}', NOW, NOW, NOW, RESOURCE_SCOPE_ID),
    )
    db.execute(
        "INSERT INTO close_obligations (attempt_id, root_conversation_id, "
        "phase, created_at, updated_at) VALUES (?, ?, 'awaiting_blocker_resolution', ?, ?)",
        (RESOURCE_ATTEMPT_ID, RESOURCE_ROOT_ID, NOW, NOW),
    )
    db.execute(
        "INSERT INTO close_attempt_members (attempt_id, conversation_id, member_role, "
        "continuation_ordinal, captured_state_kind, captured_runtime_role, captured_work_scope_id, "
        "captured_at) VALUES (?, ?, 'root_latest', 0, 'idle', 'user', ?, ?)",
        (RESOURCE_ATTEMPT_ID, RESOURCE_ROOT_ID, RESOURCE_SCOPE_ID, NOW),
    )
    db.execute(
        "INSERT INTO close_attempt_scopes (attempt_id, scope, captured_worktree_identity, "
        "captured_worktree_fingerprint, captured_worktree_locator, captured_at) "
        "VALUES (?, ?, ?, ?, 'git_path_bytes_hex_v1:' || lower(hex(CAST(? AS BLOB))), ?)",
        (RESOURCE_ATTEMPT_ID, RESOURCE_SCOPE_ID, WORKTREE_ID, WORKTREE_FINGERPRINT, WORKTREE_PATH, NOW),
    )
    db.execute("UPDATE close_obligations SET topology_sealed=1 WHERE attempt_id=?", (RESOURCE_ATTEMPT_ID,))
    for phase in ('settling_active_work', 'awaiting_retirement_inspection'):
        db.execute("UPDATE close_obligations SET phase=? WHERE attempt_id=?", (phase, RESOURCE_ATTEMPT_ID))
    db.execute(
        "INSERT INTO close_retirement_inspections (attempt_id, scope, generation, fingerprint, inspected_at) "
        "VALUES (?, ?, 'g', 'f', ?)", (RESOURCE_ATTEMPT_ID, RESOURCE_SCOPE_ID, NOW),
    )
    generation, fingerprint = _aggregate(db)
    db.execute(
        "UPDATE close_obligations SET inspection_generation=?, inspection_fingerprint=?, "
        "phase='retirement_requested' WHERE attempt_id=?", (generation, fingerprint, RESOURCE_ATTEMPT_ID),
    )
    key = (RESOURCE_ATTEMPT_ID, RESOURCE_SCOPE_ID, generation, fingerprint)
    db.execute(
        "INSERT INTO close_retirement_inventories (attempt_id, scope, inspection_generation, "
        "inspection_fingerprint, captured_at) VALUES (?, ?, ?, ?, ?)", (*key, NOW),
    )
    resources = (("worktree", "worktree", "worktree_id_v1", WORKTREE_ID),
                 ("browser_session", "opaque", "opaque_string_v1", BROWSER_ID))
    for resource in resources:
        db.execute(
            "INSERT INTO close_expected_retirement_resources (attempt_id, scope, inspection_generation, "
            "inspection_fingerprint, resource_kind, identity_kind, identity_codec, identity_value) "
            "VALUES (?, ?, ?, ?, ?, ?, ?, ?)", (*key, *resource),
        )
    db.execute("UPDATE close_retirement_inventories SET sealed=1 WHERE attempt_id=?", (RESOURCE_ATTEMPT_ID,))
    for resource, proof, reason, detail in (
        (resources[0], 'residual', 'removal_failed', 'fixture65 retained worktree'),
        (resources[1], 'retired', None, None),
    ):
        db.execute(
            "INSERT INTO close_retirement_resources (attempt_id, scope, inspection_generation, "
            "inspection_fingerprint, resource_kind, identity_kind, identity_codec, identity_value, "
            "proof_kind, residual_reason, detail, created_at, updated_at) "
            "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            (*key, *resource, proof, reason, detail, NOW, NOW),
        )
    db.execute("UPDATE close_obligations SET phase='needs_repair' WHERE attempt_id=?", (RESOURCE_ATTEMPT_ID,))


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
    _populate_resources(db)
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
    _validate_resources(db)
    fk_errors = db.execute("PRAGMA foreign_key_check").fetchall()
    if fk_errors:
        raise RuntimeError(f"schema-65 Close fixture has foreign-key violations: {fk_errors[:10]!r}")


def validate(db: sqlite3.Connection) -> None:
    """Assert Close storage retirement and preservation of the fixture root/scope."""
    db.execute("PRAGMA foreign_keys=ON")
    retired_tables = db.execute(
        "SELECT name FROM sqlite_schema WHERE name GLOB 'close_*' ORDER BY name"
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
    _validate_preserved_resources(db, (None, None))
    fk_errors = db.execute("PRAGMA foreign_key_check").fetchall()
    if fk_errors:
        raise RuntimeError(f"post-migration fixture has foreign-key violations: {fk_errors[:10]!r}")


def _validate_preserved_resources(
    db: sqlite3.Connection, expected_identity: tuple[str | None, str | None],
) -> None:
    root = db.execute(
        "SELECT id, work_scope_id, archived, state_kind, runtime_role FROM conversations WHERE id=?",
        (RESOURCE_ROOT_ID,),
    ).fetchone()
    if root != (RESOURCE_ROOT_ID, RESOURCE_SCOPE_ID, 0, 'idle', 'user'):
        raise RuntimeError(f"resource fixture root was not preserved open: {root!r}")
    scope = db.execute(
        "SELECT id, authority_kind, lifecycle, environment_kind, cwd, worktree_path, "
        "worktree_id, worktree_fingerprint FROM work_scopes WHERE id=?", (RESOURCE_SCOPE_ID,),
    ).fetchone()
    if scope != (RESOURCE_SCOPE_ID, 'work', 'active', 'allocated_worktree', WORKTREE_PATH,
                 WORKTREE_PATH, *expected_identity):
        raise RuntimeError(f"resource fixture scope/identities were not preserved: {scope!r}")
    pending = db.execute("SELECT archived, state_kind FROM conversations WHERE id=?",
                         (ROOT_CONVERSATION_ID,)).fetchone()
    if pending != (0, 'idle'):
        raise RuntimeError(f"pending fixture root was not preserved open: {pending!r}")


def _validate_resources(db: sqlite3.Connection) -> None:
    _validate_preserved_resources(db, (WORKTREE_ID, WORKTREE_FINGERPRINT))
    generation, fingerprint = _aggregate(db)
    expected_generation = f"v1{len(RESOURCE_SCOPE_ID.encode('utf-8'))}:{RESOURCE_SCOPE_ID}1:g"
    expected_fingerprint = f"v1{len(RESOURCE_SCOPE_ID.encode('utf-8'))}:{RESOURCE_SCOPE_ID}1:f"
    if (generation, fingerprint) != (expected_generation, expected_fingerprint):
        raise RuntimeError("unexpected resource inspection aggregate")
    rows = db.execute(
        "SELECT o.root_conversation_id, o.phase, o.topology_sealed, m.conversation_id, "
        "m.member_role, m.continuation_ordinal, m.captured_state_kind, m.captured_runtime_role, "
        "s.scope, s.captured_worktree_identity, s.captured_worktree_fingerprint, "
        "s.captured_worktree_locator, i.generation, i.fingerprint, i.inspected_at, v.sealed, "
        "e.resource_kind, e.identity_kind, e.identity_codec, e.identity_value, "
        "r.proof_kind, r.absence_basis, r.residual_reason, r.detail "
        "FROM close_obligations o JOIN close_attempt_members m ON m.attempt_id=o.attempt_id "
        "JOIN close_attempt_scopes s ON s.attempt_id=m.attempt_id AND s.scope=m.captured_work_scope_id "
        "JOIN close_retirement_inspections i ON i.attempt_id=s.attempt_id AND i.scope=s.scope "
        "JOIN close_retirement_inventories v ON v.attempt_id=s.attempt_id AND v.scope=s.scope "
        "AND v.inspection_generation=o.inspection_generation AND v.inspection_fingerprint=o.inspection_fingerprint "
        "JOIN close_expected_retirement_resources e USING (attempt_id, scope, inspection_generation, inspection_fingerprint) "
        "JOIN close_retirement_resources r ON r.attempt_id=e.attempt_id AND r.scope=e.scope "
        "AND r.inspection_generation=e.inspection_generation AND r.inspection_fingerprint=e.inspection_fingerprint "
        "AND r.resource_kind=e.resource_kind AND r.identity_kind=e.identity_kind "
        "AND r.identity_codec=e.identity_codec AND r.identity_value=e.identity_value "
        "WHERE o.attempt_id=? AND o.inspection_generation=? AND o.inspection_fingerprint=? "
        "ORDER BY e.resource_kind", (RESOURCE_ATTEMPT_ID, generation, fingerprint),
    ).fetchall()
    common = (RESOURCE_ROOT_ID, 'needs_repair', 1, RESOURCE_ROOT_ID, 'root_latest', 0, 'idle', 'user',
              RESOURCE_SCOPE_ID, WORKTREE_ID, WORKTREE_FINGERPRINT,
              'git_path_bytes_hex_v1:' + WORKTREE_PATH.encode().hex(), 'g', 'f', NOW, 1)
    expected = [
        (*common, 'browser_session', 'opaque', 'opaque_string_v1', BROWSER_ID, 'retired', None, None, None),
        (*common, 'worktree', 'worktree', 'worktree_id_v1', WORKTREE_ID, 'residual', None,
         'removal_failed', 'fixture65 retained worktree'),
    ]
    if rows != expected:
        raise RuntimeError(f"unexpected resource inspection/inventory/proof join: {rows!r}")
    for table, count in (("close_attempt_members", 1), ("close_attempt_scopes", 1),
                         ("close_retirement_inspections", 1), ("close_retirement_inventories", 1),
                         ("close_expected_retirement_resources", 2), ("close_retirement_resources", 2),
                         ("close_retirement_losses", 0), ("close_retirement_resource_history", 0)):
        actual = db.execute(f"SELECT count(*) FROM {table} WHERE attempt_id=?", (RESOURCE_ATTEMPT_ID,)).fetchone()[0]
        if actual != count:
            raise RuntimeError(f"unexpected {table} resource fixture count: {actual}")


__all__ = ["EXPECTED_CHECKS", "REPORT", "populate", "validate"]
