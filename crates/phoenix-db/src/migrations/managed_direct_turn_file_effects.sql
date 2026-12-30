CREATE TABLE managed_direct_turn_file_effects (
    effect_token TEXT PRIMARY KEY NOT NULL CHECK (length(effect_token) > 0),
    request_id TEXT NOT NULL CHECK (length(request_id) > 0),
    conversation_id TEXT NOT NULL CHECK (length(conversation_id) > 0),
    turn_id INTEGER NOT NULL,
    workflow_id INTEGER NOT NULL,
    workflow_version INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    effect_id INTEGER NOT NULL,
    attempt_id INTEGER NOT NULL,
    process_incarnation INTEGER NOT NULL,
    tool_use_id TEXT NOT NULL CHECK (length(tool_use_id) > 0),
    checkout_path TEXT NOT NULL CHECK (length(checkout_path) > 0),
    checkout_identity TEXT NOT NULL CHECK (length(checkout_identity) > 0),
    leaf_name TEXT NOT NULL CHECK (length(leaf_name) > 0),
    content_sha256 TEXT NOT NULL CHECK (length(content_sha256) = 64),
    content_length INTEGER NOT NULL CHECK (content_length >= 0),
    outcome TEXT NOT NULL CHECK (outcome IN ('admitted', 'created', 'refused', 'uncertain')),
    detail TEXT,
    UNIQUE (conversation_id, turn_id, tool_use_id),
    CHECK ((outcome IN ('admitted', 'created') AND detail IS NULL)
           OR (outcome IN ('refused', 'uncertain') AND detail IS NOT NULL))
);
CREATE UNIQUE INDEX managed_direct_turn_file_effect_target_custody
ON managed_direct_turn_file_effects (checkout_identity, leaf_name)
WHERE outcome <> 'refused';
CREATE UNIQUE INDEX managed_direct_turn_file_effect_unsettled_checkout_custody
ON managed_direct_turn_file_effects (checkout_identity)
WHERE outcome IN ('admitted', 'uncertain');
CREATE TRIGGER managed_direct_turn_file_effect_identity_immutable
BEFORE UPDATE OF effect_token, request_id, conversation_id, turn_id, workflow_id,
    workflow_version, generation, effect_id, attempt_id, process_incarnation,
    tool_use_id, checkout_path, checkout_identity, leaf_name, content_sha256, content_length
ON managed_direct_turn_file_effects
BEGIN SELECT RAISE(ABORT, 'file effect identity is immutable'); END;
CREATE TRIGGER managed_direct_turn_file_effect_settle_once
BEFORE UPDATE OF outcome, detail ON managed_direct_turn_file_effects
WHEN OLD.outcome <> 'admitted' OR NEW.outcome NOT IN ('created', 'refused', 'uncertain')
BEGIN SELECT RAISE(ABORT, 'file effect already settled'); END;
CREATE TRIGGER managed_direct_turn_file_effect_no_delete
BEFORE DELETE ON managed_direct_turn_file_effects
BEGIN SELECT RAISE(ABORT, 'file effect evidence is retained'); END;
