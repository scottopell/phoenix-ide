"""Populated rows that fit the genuine schema-65 database created by v0.12.0."""

from __future__ import annotations

import hashlib
import json
import sqlite3
from typing import Any


REVIEW_STATE = r'''{"type":"awaiting_commission_review_approval","tool_use_id":"review-call-65","request":{"brief":"Review the schema-65 change","focus":"correctness"},"scope":{"kind":"committed_branch_diff","repo_root":"/fixture/repo","base":"origin/main","head":"HEAD","approved_head":null,"approved_base":"main","dirty":false,"changed_files":2,"insertions":8,"deletions":3},"assistant_message":{"message_id":"review-assistant-65","content":[{"type":"tool_use","id":"review-call-65","name":"commission_review","input":{"brief":"Review the schema-65 change","focus":"correctness"}}],"usage":{"input_tokens":12,"output_tokens":3},"display_data":{"retry_count":0},"created_at":"2025-01-01T00:00:01Z"}}'''
PROPOSALS = (
    ("pending", "pending", None, None, None),
    ("spawned", "spawned", "fixture-fork-child", None, "2025-01-02T00:00:00Z"),
    ("promoted", "promoted", None, "fixture-refinement", "2025-01-03T00:00:00Z"),
    ("dismissed", "dismissed", None, None, "2025-01-04T00:00:00Z"),
)


def populate_historical_rows(db: sqlite3.Connection, fixture: dict[str, Any]) -> None:
    """Seed valid rows for fork history and schema-65 commission-review retirement."""
    for sequence, message_type, body in (
        (
            2,
            "agent",
            '[{"type":"tool_use","id":"fixture-tool-call-65","name":"bash","input":{"command":"printf fixture"}}]',
        ),
        (
            3,
            "tool",
            '{"tool_use_id":"fixture-tool-call-65","content":"fixture\\n","is_error":false}',
        ),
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
    for scope_id in ('fixture-review-pending-scope-65',):
        db.execute(
            "INSERT INTO work_scopes (id, authority_kind, created_at, updated_at) VALUES (?, 'work', ?, ?)",
            (scope_id, '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z'),
        )
    db.execute(
        "INSERT INTO conversations "
        "(id, user_initiated, state, state_kind, state_updated_at, created_at, updated_at, work_scope_id) "
        "VALUES ('fixture-review-pending-65', 1, ?, 'awaiting_commission_review_approval', "
        "'2025-01-01T00:00:01Z', '2025-01-01T00:00:00Z', '2025-01-01T00:00:01Z', 'fixture-review-pending-scope-65')",
        (REVIEW_STATE,),
    )
    db.execute(
        "INSERT INTO messages (message_id, conversation_id, sequence_id, message_type, content, created_at) "
        "VALUES ('review-prior-user-65', 'fixture-review-pending-65', 4, 'user', '{\"text\":\"Review this\"}', '2025-01-01T00:00:00Z')"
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
    review_state = db.execute(
        "SELECT state, state_kind FROM conversations WHERE id = 'fixture-review-pending-65'"
    ).fetchone()
    if review_state != ('{\"type\":\"idle\"}', 'idle'):
        raise RuntimeError(f"pending commission-review state was not reset to idle: {review_state!r}")
    review_messages = db.execute(
        "SELECT sequence_id, message_id, message_type, content FROM messages "
        "WHERE conversation_id = 'fixture-review-pending-65' ORDER BY sequence_id"
    ).fetchall()
    expected_terminal_id = 'commission-review-retired-' + hashlib.sha256(
        b'commission-review-retirement\0fixture-review-pending-65\0review-call-65'
    ).hexdigest()
    if len(review_messages) != 3 or review_messages[0][1] != 'review-prior-user-65':
        raise RuntimeError(f"pending commission-review transcript shape changed: {review_messages!r}")
    if (review_messages[1][0:3] != (5, 'review-assistant-65', 'agent') or
            review_messages[2][0:3] != (6, expected_terminal_id, 'tool')):
        raise RuntimeError(f"commission-review recovery transcript order/identity changed: {review_messages!r}")
    assistant_content = json.loads(review_messages[1][3])
    if assistant_content != [{
        "type": "tool_use",
        "id": "review-call-65",
        "name": "commission_review",
        "input": {"brief": "Review the schema-65 change", "focus": "correctness"},
    }]:
        raise RuntimeError(f"commission-review assistant call changed: {assistant_content!r}")
    recovered_result = json.loads(review_messages[2][3])
    if (recovered_result.get('tool_use_id') != 'review-call-65' or
            recovered_result.get('is_error') is not True or
            'retired' not in recovered_result.get('content', '').lower()):
        raise RuntimeError(f"commission-review tool call was not settled with the retirement error: {recovered_result!r}")
    settlement = db.execute(
        "SELECT terminal_message_id, reason FROM conversation_recovery_settlements "
        "WHERE conversation_id = 'fixture-review-pending-65'"
    ).fetchone()
    if settlement != (expected_terminal_id, 'retired_tool_call'):
        raise RuntimeError(f"commission-review settlement row changed: {settlement!r}")
    settlement_count = db.execute(
        "SELECT COUNT(*) FROM conversation_recovery_settlements "
        "WHERE conversation_id = 'fixture-review-pending-65'"
    ).fetchone()[0]
    if settlement_count != 1:
        raise RuntimeError(f"migration 69 duplicated or lost the migration-68 settlement: {settlement_count}")

    messages = db.execute(
        "SELECT sequence_id, message_id, message_type, content FROM messages "
        "WHERE conversation_id = 'fixture-conversation-65' ORDER BY sequence_id"
    ).fetchall()
    expected_tail = [
        (
            2,
            "fixture-message-2-65",
            "agent",
            '[{"type":"tool_use","id":"fixture-tool-call-65","name":"bash","input":{"command":"printf fixture"}}]',
        ),
        (
            3,
            "fixture-message-3-65",
            "tool",
            '{"tool_use_id":"fixture-tool-call-65","content":"fixture\\n","is_error":false}',
        ),
    ]
    if len(messages) != 3 or messages[1:] != expected_tail:
        raise RuntimeError(f"historical message chronology/content/IDs changed: {messages!r}")
    user_sequence, user_id, user_type, user_content = messages[0]
    user_object = json.loads(user_content)
    if user_sequence != 1 or user_id != 'fixture-user-message-65' or user_type != 'user':
        raise RuntimeError(f"historical user message identity/type changed: {messages[0]!r}")
    if not isinstance(user_object, dict) or not isinstance(user_object.get('text'), str) or 'type' in user_object:
        raise RuntimeError(f"historical StoredUserContent shape changed: {user_content!r}")
    agent_block = json.loads(messages[1][3])[0]
    tool_result = json.loads(messages[2][3])
    if agent_block.get('id') != tool_result.get('tool_use_id'):
        raise RuntimeError(f"historical agent/tool call IDs do not match: {agent_block!r} / {tool_result!r}")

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
