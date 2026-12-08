-- Benign seed for the frozen genuine-201 database. No schema changes;
-- migration history is owned exclusively by the frozen binary.
INSERT INTO product_conversations (id, kind, ordinary_lifecycle)
VALUES ('synthetic-runtime-product', 'ordinary', 'open');

INSERT INTO work_scopes (
    id, authority_kind, lifecycle, created_at, updated_at,
    environment_kind, cwd, worktree_path, branch_name, base_branch
) VALUES (
    'synthetic-runtime-work-scope', 'work', 'active',
    '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z',
    'unowned_cwd', '/tmp/phoenix-runtime-synthetic', NULL, NULL, NULL
);
INSERT INTO product_conversation_work_scopes (work_scope_id, product_conversation_id)
VALUES ('synthetic-runtime-work-scope', 'synthetic-runtime-product');

INSERT INTO conversations (
    id, product_conversation_id, slug, title, parent_conversation_id,
    user_initiated, state, state_kind, state_updated_at, created_at, updated_at,
    archived, transcript_generation, model, llm_language,
    cm_kind, runtime_role, work_scope_id
) VALUES
(
    'synthetic-runtime-parent', 'synthetic-runtime-product', 'synthetic-runtime-parent',
    'Synthetic runtime parent', NULL,
    1, '{"type":"context_exhausted","summary":"Synthetic handoff"}',
    'context_exhausted', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z',
    '2026-01-01T00:00:00Z', 0, 1, 'claude-sonnet-4-6', 'phoenix-native',
    'direct', 'user', 'synthetic-runtime-work-scope'
);

BEGIN;
PRAGMA defer_foreign_keys = ON;
INSERT INTO product_continuation_reservations (
    predecessor_conversation_id, successor_conversation_id, product_conversation_id
) VALUES (
    'synthetic-runtime-parent', 'synthetic-runtime-successor', 'synthetic-runtime-product'
);
UPDATE conversations
SET continued_in_conv_id = 'synthetic-runtime-successor'
WHERE id = 'synthetic-runtime-parent';

INSERT INTO conversations (
    id, product_conversation_id, slug, title, parent_conversation_id,
    user_initiated, state, state_kind, state_updated_at, created_at, updated_at,
    archived, transcript_generation, model, llm_language,
    cm_kind, runtime_role, work_scope_id
) VALUES
(
    'synthetic-runtime-successor', 'synthetic-runtime-product', 'synthetic-runtime-successor',
    'Synthetic runtime successor', NULL,
    1, '{"type":"idle"}', 'idle', '2026-01-01T00:00:00Z',
    '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 0, 1,
    'claude-sonnet-4-6', 'phoenix-native', 'direct', 'user',
    'synthetic-runtime-work-scope'
),
(
    'synthetic-runtime-child', 'synthetic-runtime-product', 'synthetic-runtime-child',
    'Synthetic runtime child',
    'synthetic-runtime-parent', 0,
    '{"type":"completed","result":"Synthetic accepted child result marker."}',
    'completed', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z',
    '2026-01-01T00:00:00Z', 0, 1, 'claude-sonnet-4-6', 'phoenix-native',
    'explore', 'sub_agent', 'synthetic-runtime-work-scope'
);

DELETE FROM product_continuation_reservations
WHERE predecessor_conversation_id = 'synthetic-runtime-parent';
COMMIT;

INSERT INTO messages (message_id, conversation_id, sequence_id, message_type, content, created_at)
VALUES
    (
        'synthetic-runtime-child-submit', 'synthetic-runtime-child', 1, 'agent',
        '[{"type":"tool_use","id":"synthetic-submit-result","name":"submit_result","input":{"result":"Synthetic accepted child result marker."}}]',
        '2026-01-01T00:00:00Z'
    ),
    (
        'synthetic-runtime-child-submit-receipt', 'synthetic-runtime-child', 2, 'tool',
        '{"tool_use_id":"synthetic-submit-result","content":"Sub-agent result recorded.","is_error":false}',
        '2026-01-01T00:00:01Z'
    );

INSERT INTO sub_agent_batches (
    batch_id, parent_conversation_id, parallel_work_qualified, admitted_at_unix_micros
) VALUES ('synthetic-runtime-initial-batch', 'synthetic-runtime-parent', 0, 10);
INSERT INTO sub_agent_runs (
    child_conversation_id, batch_id, ordinal, execution_authority,
    max_turns, timeout_millis, terminal_cause, terminal_at_unix_micros,
    parent_accepted_at_unix_micros
) VALUES (
    'synthetic-runtime-child', 'synthetic-runtime-initial-batch', 0, 'read_only',
    5, 1000, 'submit_result', 20, 30
);
