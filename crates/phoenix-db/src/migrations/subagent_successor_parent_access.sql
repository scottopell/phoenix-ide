CREATE VIEW sub_agent_continuation_parents AS
SELECT parent.id AS parent_conversation_id, child.id AS child_conversation_id
FROM conversations child
JOIN sub_agent_runs initial ON initial.run_id = child.id
    AND initial.predecessor_run_id IS NULL
JOIN sub_agent_batches spawning_batch ON spawning_batch.batch_id = initial.batch_id
    AND spawning_batch.parent_conversation_id = child.parent_conversation_id
JOIN conversations spawning_parent ON spawning_parent.id = spawning_batch.parent_conversation_id
    AND spawning_parent.product_conversation_id = child.product_conversation_id
JOIN conversations parent ON parent.product_conversation_id = child.product_conversation_id
    AND parent.runtime_role = spawning_parent.runtime_role
JOIN product_conversations product ON product.id = parent.product_conversation_id
LEFT JOIN work_scopes scope ON scope.id = child.work_scope_id
WHERE child.runtime_role = 'sub_agent' AND child.archived = 0
  AND parent.parent_conversation_id IS NULL AND parent.continued_in_conv_id IS NULL
  AND parent.archived = 0
  AND (
      (parent.runtime_role = 'user' AND product.kind = 'ordinary' AND product.ordinary_lifecycle = 'open'
       AND (
           (child.work_scope_id = parent.work_scope_id AND scope.lifecycle = 'active'
            AND (initial.execution_authority = 'read_only' OR scope.authority_kind = 'work')
            AND EXISTS (
                SELECT 1 FROM product_conversation_work_scopes owner
                WHERE owner.work_scope_id = scope.id AND owner.product_conversation_id = product.id
            )
            AND NOT EXISTS (
                SELECT 1 FROM product_conversation_work_scope_repairs
                WHERE work_scope_id = scope.id
                UNION ALL
                SELECT 1 FROM product_conversation_work_scope_missing_owners
                WHERE work_scope_id = scope.id
            ))
           OR (parent.id = spawning_parent.id AND parent.work_scope_id IS NULL
               AND child.work_scope_id IS NULL AND initial.execution_authority = 'read_only')
       ))
      OR (parent.runtime_role = 'coordinator' AND product.kind = 'coordinator'
          AND parent.coordinator_head = 1 AND child.work_scope_id IS NULL
          AND initial.execution_authority = 'read_only' AND child.cm_kind = 'explore'
          AND child.sub_agent_cwd_override IS NULL)
  );

DROP TRIGGER sub_agent_runs_validate_insert;

CREATE TRIGGER sub_agent_runs_validate_insert
BEFORE INSERT ON sub_agent_runs
FOR EACH ROW WHEN
    NOT EXISTS (
        SELECT 1 FROM conversations child
        JOIN sub_agent_batches batch ON batch.batch_id = NEW.batch_id
        WHERE child.id = NEW.child_conversation_id
          AND child.runtime_role = 'sub_agent'
          AND (
              (NEW.predecessor_run_id IS NULL AND child.parent_conversation_id = batch.parent_conversation_id)
              OR (NEW.predecessor_run_id IS NOT NULL AND EXISTS (
                  SELECT 1 FROM sub_agent_continuation_parents authorized
                  WHERE authorized.parent_conversation_id = batch.parent_conversation_id
                    AND authorized.child_conversation_id = child.id
              ))
          )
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
