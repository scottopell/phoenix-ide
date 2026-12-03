ALTER TABLE sub_agent_batches
    ADD COLUMN origin_assistant_message_id TEXT CHECK(length(trim(origin_assistant_message_id)) > 0);
ALTER TABLE sub_agent_batches
    ADD COLUMN origin_tool_use_id TEXT CHECK(
        (origin_tool_use_id IS NULL) = (origin_assistant_message_id IS NULL)
        AND (origin_tool_use_id IS NULL OR length(trim(origin_tool_use_id)) > 0));
CREATE UNIQUE INDEX sub_agent_continuations_exact_call
    ON sub_agent_batches(parent_conversation_id, origin_assistant_message_id, origin_tool_use_id)
    WHERE origin_assistant_message_id IS NOT NULL;

DROP TRIGGER sub_agent_runs_validate_insert;
DROP TRIGGER sub_agent_runs_immutable_identity;
DROP TRIGGER sub_agent_runs_monotonic_lifecycle;
ALTER TABLE sub_agent_runs RENAME TO sub_agent_runs_before_continuation;

CREATE TABLE sub_agent_runs (
    child_conversation_id TEXT NOT NULL
        REFERENCES conversations(id) ON DELETE CASCADE,
    batch_id TEXT NOT NULL REFERENCES sub_agent_batches(batch_id) ON DELETE CASCADE,
    predecessor_run_id TEXT UNIQUE REFERENCES sub_agent_runs(run_id) ON DELETE CASCADE,
    run_id TEXT GENERATED ALWAYS AS (
        CASE WHEN predecessor_run_id IS NULL THEN child_conversation_id ELSE batch_id END
    ) STORED NOT NULL UNIQUE,
    instruction_supplied INTEGER CHECK(instruction_supplied IN (0, 1)),
    superseded_terminal_state TEXT,
    ordinal INTEGER NOT NULL
        CHECK(typeof(ordinal) = 'integer' AND ordinal >= 0),
    execution_authority TEXT NOT NULL
        CHECK(execution_authority IN ('read_only', 'write_capable')),
    max_turns INTEGER NOT NULL DEFAULT 1
        CHECK(typeof(max_turns) = 'integer' AND max_turns > 0),
    timeout_millis INTEGER NOT NULL DEFAULT 1
        CHECK(typeof(timeout_millis) = 'integer' AND timeout_millis > 0),
    cancellation_requested_at_unix_micros INTEGER
        CHECK(cancellation_requested_at_unix_micros IS NULL OR (
            typeof(cancellation_requested_at_unix_micros) = 'integer'
            AND cancellation_requested_at_unix_micros >= 0
        )),
    cancellation_cause TEXT CHECK(cancellation_cause IS NULL OR cancellation_cause IN ('timed_out', 'cancelled')),
    initial_dispatch_claimed_at_unix_micros INTEGER
        CHECK(initial_dispatch_claimed_at_unix_micros IS NULL OR (
            typeof(initial_dispatch_claimed_at_unix_micros) = 'integer'
            AND initial_dispatch_claimed_at_unix_micros >= 0
        )),
    terminal_cause TEXT CHECK(terminal_cause IS NULL OR terminal_cause IN (
        'submit_result', 'submit_error', 'timed_out', 'cancelled',
        'turn_limit', 'budget_exhausted', 'implicit_completion', 'runtime_failure', 'context_exhausted'
    )),
    terminal_at_unix_micros INTEGER
        CHECK(terminal_at_unix_micros IS NULL OR (
            typeof(terminal_at_unix_micros) = 'integer' AND terminal_at_unix_micros >= 0
        )),
    parent_accepted_at_unix_micros INTEGER
        CHECK(parent_accepted_at_unix_micros IS NULL OR (
            typeof(parent_accepted_at_unix_micros) = 'integer'
            AND parent_accepted_at_unix_micros >= 0
        )),
    UNIQUE(batch_id, ordinal),
    CHECK((predecessor_run_id IS NULL) = (instruction_supplied IS NULL)),
    CHECK(predecessor_run_id IS NULL OR ordinal = 0),
    CHECK(superseded_terminal_state IS NULL OR parent_accepted_at_unix_micros IS NOT NULL),
    CHECK((terminal_cause IS NULL) = (terminal_at_unix_micros IS NULL)),
    CHECK(parent_accepted_at_unix_micros IS NULL OR terminal_at_unix_micros IS NOT NULL)
);

INSERT INTO sub_agent_runs (
    child_conversation_id, batch_id, ordinal, execution_authority, max_turns, timeout_millis,
    cancellation_requested_at_unix_micros, cancellation_cause, initial_dispatch_claimed_at_unix_micros,
    terminal_cause, terminal_at_unix_micros, parent_accepted_at_unix_micros
)
SELECT
    child_conversation_id, batch_id, ordinal, execution_authority, max_turns, timeout_millis,
    cancellation_requested_at_unix_micros, cancellation_cause, initial_dispatch_claimed_at_unix_micros,
    terminal_cause, terminal_at_unix_micros, parent_accepted_at_unix_micros
FROM sub_agent_runs_before_continuation;

DROP TABLE sub_agent_runs_before_continuation;

CREATE INDEX sub_agent_runs_parent_delivery_owed
    ON sub_agent_runs(terminal_at_unix_micros, parent_accepted_at_unix_micros, child_conversation_id);
CREATE INDEX sub_agent_runs_batch ON sub_agent_runs(batch_id, ordinal);

CREATE INDEX sub_agent_runs_by_child ON sub_agent_runs(child_conversation_id);
CREATE UNIQUE INDEX sub_agent_current_run_by_child
    ON sub_agent_runs(child_conversation_id) WHERE superseded_terminal_state IS NULL;

CREATE TRIGGER sub_agent_runs_validate_insert
BEFORE INSERT ON sub_agent_runs
FOR EACH ROW WHEN
    NOT EXISTS (
        SELECT 1 FROM conversations child
        JOIN sub_agent_batches batch ON batch.batch_id = NEW.batch_id
        WHERE child.id = NEW.child_conversation_id
          AND child.runtime_role = 'sub_agent'
          AND child.parent_conversation_id = batch.parent_conversation_id
    )
    OR (NEW.predecessor_run_id IS NOT NULL AND NOT EXISTS (
        SELECT 1 FROM sub_agent_runs predecessor
        JOIN sub_agent_batches batch ON batch.batch_id = NEW.batch_id
        WHERE predecessor.run_id = NEW.predecessor_run_id
          AND predecessor.child_conversation_id = NEW.child_conversation_id
          AND predecessor.execution_authority = NEW.execution_authority
          AND predecessor.parent_accepted_at_unix_micros IS NOT NULL
          AND predecessor.terminal_cause IN ('submit_result', 'turn_limit', 'budget_exhausted')
          AND predecessor.superseded_terminal_state IS NOT NULL
          AND batch.origin_assistant_message_id IS NOT NULL
    ))
    OR (
        NEW.execution_authority = 'write_capable'
        AND EXISTS (
            SELECT 1
            FROM sub_agent_batches incoming
            JOIN sub_agent_batches existing_batch
              ON existing_batch.parent_conversation_id = incoming.parent_conversation_id
            JOIN sub_agent_runs existing_run ON existing_run.batch_id = existing_batch.batch_id
            WHERE incoming.batch_id = NEW.batch_id
              AND incoming.parallel_work_qualified = 0
              AND existing_run.execution_authority = 'write_capable'
              AND existing_run.parent_accepted_at_unix_micros IS NULL
        )
    )
BEGIN
    SELECT RAISE(ABORT, 'sub-agent run is not admissible');
END;

CREATE TRIGGER sub_agent_runs_immutable_identity
BEFORE UPDATE OF child_conversation_id, batch_id, ordinal, execution_authority,
    max_turns, timeout_millis, predecessor_run_id, instruction_supplied
ON sub_agent_runs
FOR EACH ROW
BEGIN
    SELECT RAISE(ABORT, 'sub-agent run identity is immutable');
END;

CREATE TRIGGER sub_agent_runs_monotonic_lifecycle
BEFORE UPDATE ON sub_agent_runs
FOR EACH ROW WHEN
    (OLD.cancellation_requested_at_unix_micros IS NOT NULL AND
     NEW.cancellation_requested_at_unix_micros IS NOT OLD.cancellation_requested_at_unix_micros)
    OR (OLD.initial_dispatch_claimed_at_unix_micros IS NOT NULL AND
        NEW.initial_dispatch_claimed_at_unix_micros IS NOT OLD.initial_dispatch_claimed_at_unix_micros)
    OR (OLD.superseded_terminal_state IS NOT NULL AND
        NEW.superseded_terminal_state IS NOT OLD.superseded_terminal_state)
    OR (OLD.terminal_cause IS NOT NULL AND (
        NEW.terminal_cause IS NOT OLD.terminal_cause
        OR NEW.terminal_at_unix_micros IS NOT OLD.terminal_at_unix_micros
    ))
    OR (OLD.parent_accepted_at_unix_micros IS NOT NULL AND
        NEW.parent_accepted_at_unix_micros IS NOT OLD.parent_accepted_at_unix_micros)
    OR (NEW.initial_dispatch_claimed_at_unix_micros IS NOT NULL
        AND OLD.initial_dispatch_claimed_at_unix_micros IS NULL
        AND OLD.cancellation_requested_at_unix_micros IS NOT NULL)
BEGIN
    SELECT RAISE(ABORT, 'sub-agent lifecycle facts are monotonic');
END;
