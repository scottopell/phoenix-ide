CREATE TABLE managed_direct_turn_edits (
    effect_token TEXT PRIMARY KEY NOT NULL,
    request_id TEXT NOT NULL,
    conversation_id TEXT NOT NULL,
    turn_id INTEGER NOT NULL,
    workflow_id INTEGER NOT NULL,
    workflow_version INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    effect_id INTEGER NOT NULL,
    attempt_id INTEGER NOT NULL,
    process_incarnation INTEGER NOT NULL,
    tool_use_id TEXT NOT NULL,
    checkout_path TEXT NOT NULL,
    checkout_identity TEXT NOT NULL,
    leaf_name TEXT NOT NULL,
    custody_workspace TEXT NOT NULL,
    custody_workspace_identity TEXT NOT NULL,
    expected_sha256 TEXT NOT NULL,
    expected_length INTEGER NOT NULL CHECK (expected_length >= 0),
    replacement_sha256 TEXT NOT NULL,
    replacement_length INTEGER NOT NULL CHECK (replacement_length >= 0),
    outcome TEXT NOT NULL CHECK (outcome IN ('admitted', 'refused', 'exchanged', 'conflict', 'uncertain')),
    detail TEXT,
    UNIQUE (conversation_id, turn_id, tool_use_id),
    CHECK ((outcome IN ('admitted', 'exchanged') AND detail IS NULL)
        OR (outcome IN ('refused', 'conflict', 'uncertain') AND detail IS NOT NULL))
);
CREATE UNIQUE INDEX managed_direct_turn_edit_checkout_pending
    ON managed_direct_turn_edits(checkout_identity)
    WHERE outcome IN ('admitted', 'uncertain');
CREATE TRIGGER managed_direct_turn_edit_identity_immutable
BEFORE UPDATE ON managed_direct_turn_edits
WHEN NEW.effect_token IS NOT OLD.effect_token OR NEW.request_id IS NOT OLD.request_id
  OR NEW.conversation_id IS NOT OLD.conversation_id OR NEW.turn_id IS NOT OLD.turn_id
  OR NEW.workflow_id IS NOT OLD.workflow_id OR NEW.workflow_version IS NOT OLD.workflow_version
  OR NEW.generation IS NOT OLD.generation OR NEW.effect_id IS NOT OLD.effect_id
  OR NEW.attempt_id IS NOT OLD.attempt_id OR NEW.process_incarnation IS NOT OLD.process_incarnation
  OR NEW.tool_use_id IS NOT OLD.tool_use_id OR NEW.checkout_path IS NOT OLD.checkout_path
  OR NEW.checkout_identity IS NOT OLD.checkout_identity OR NEW.leaf_name IS NOT OLD.leaf_name
  OR NEW.custody_workspace IS NOT OLD.custody_workspace
  OR NEW.custody_workspace_identity IS NOT OLD.custody_workspace_identity
  OR NEW.expected_sha256 IS NOT OLD.expected_sha256 OR NEW.expected_length IS NOT OLD.expected_length
  OR NEW.replacement_sha256 IS NOT OLD.replacement_sha256 OR NEW.replacement_length IS NOT OLD.replacement_length
BEGIN SELECT RAISE(ABORT, 'managed edit identity immutable'); END;
CREATE TRIGGER managed_direct_turn_edit_settle_once
BEFORE UPDATE ON managed_direct_turn_edits
WHEN OLD.outcome <> 'admitted' OR NEW.outcome = 'admitted'
BEGIN SELECT RAISE(ABORT, 'managed edit must settle once'); END;
CREATE TRIGGER managed_direct_turn_edit_no_delete
BEFORE DELETE ON managed_direct_turn_edits
BEGIN SELECT RAISE(ABORT, 'managed edit custody must be retained'); END;
