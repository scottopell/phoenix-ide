"""Populated rows that fit the genuine schema-65 database created by v0.12.0."""

from __future__ import annotations

import sqlite3
from typing import Any


PROPOSALS = (
    ("pending", "pending", None, None, None),
    ("spawned", "spawned", "fixture-fork-child", None, "2025-01-02T00:00:00Z"),
    ("promoted", "promoted", None, "fixture-refinement", "2025-01-03T00:00:00Z"),
    ("dismissed", "dismissed", None, None, "2025-01-04T00:00:00Z"),
)


def populate_historical_rows(db: sqlite3.Connection, fixture: dict[str, Any]) -> None:
    """Seed valid rows in migration-16 fork proposals and multi-message history."""
    for sequence, message_type, body in (
        (2, "assistant", '[{"type":"text","text":"Historical assistant reply"}]'),
        (3, "tool", '[{"type":"text","text":"Historical tool result"}]'),
    ):
        db.execute(
            "INSERT INTO messages (message_id, conversation_id, sequence_id, message_type, content, created_at) "
            "VALUES (?, ?, ?, ?, ?, ?)",
            (
                f"fixture-message-{sequence}-65",
                fixture["conversation_id"],
                sequence,
                message_type,
                body,
                f"2025-01-01T00:00:0{sequence}Z",
            ),
        )
    for proposal_id, status, fork_id, refinement_id, resolved_at in PROPOSALS:
        db.execute(
            "INSERT INTO fork_proposals "
            "(id, origin_conv_id, task_file, title, priority, body, status, fork_conv_id, "
            "refinement_conv_id, created_at, resolved_at) "
            "VALUES (?, ?, 'tasks/fixture.md', ?, 'p1', ?, ?, ?, ?, '2025-01-01T00:00:00Z', ?)",
            (
                f"fixture-proposal-{proposal_id}-65",
                fixture["conversation_id"],
                f"Fixture {proposal_id} proposal",
                f"Body for {proposal_id}",
                status,
                fork_id,
                refinement_id,
                resolved_at,
            ),
        )


def validate_historical_rows(db: sqlite3.Connection) -> None:
    messages = db.execute(
        "SELECT sequence_id, message_type, content FROM messages "
        "WHERE conversation_id = 'fixture-conversation-65' ORDER BY sequence_id"
    ).fetchall()
    expected_messages = [
        (1, "user", '[{"type":"text","text":"Historical prefix-65 migration fixture"}]'),
        (2, "assistant", '[{"type":"text","text":"Historical assistant reply"}]'),
        (3, "tool", '[{"type":"text","text":"Historical tool result"}]'),
    ]
    if messages != expected_messages:
        raise RuntimeError(f"historical message chronology/content changed: {messages!r}")

    proposals = db.execute(
        "SELECT id, status, fork_conv_id, refinement_conv_id, resolved_at "
        "FROM fork_proposals WHERE origin_conv_id = 'fixture-conversation-65' ORDER BY id"
    ).fetchall()
    expected = {
        "fixture-proposal-pending-65": ("dismissed", None, None),
        "fixture-proposal-spawned-65": ("spawned", "fixture-fork-child", None),
        "fixture-proposal-promoted-65": ("promoted", None, "fixture-refinement"),
        "fixture-proposal-dismissed-65": ("dismissed", None, None),
    }
    if len(proposals) != len(expected):
        raise RuntimeError(f"fork proposal history row count changed: {proposals!r}")
    for proposal_id, status, fork_id, refinement_id, resolved_at in proposals:
        expected_status, expected_fork, expected_refinement = expected[proposal_id]
        if (status, fork_id, refinement_id) != (expected_status, expected_fork, expected_refinement):
            raise RuntimeError(f"fork proposal {proposal_id} changed unexpectedly: {proposals!r}")
        expected_resolution = {
            "fixture-proposal-pending-65": None,
            "fixture-proposal-spawned-65": "2025-01-02T00:00:00Z",
            "fixture-proposal-promoted-65": "2025-01-03T00:00:00Z",
            "fixture-proposal-dismissed-65": "2025-01-04T00:00:00Z",
        }[proposal_id]
        if proposal_id == "fixture-proposal-pending-65":
            if resolved_at is None or not resolved_at.endswith("+00:00"):
                raise RuntimeError(f"pending proposal has unexpected migration resolution time: {resolved_at!r}")
        elif resolved_at != expected_resolution:
            raise RuntimeError(f"pre-resolved proposal {proposal_id} timestamp changed: {resolved_at!r}")
