DROP VIEW sub_agent_continuation_parents;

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
            AND (initial.execution_authority = 'read_only' OR scope.authority_kind IN ('direct', 'work'))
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
