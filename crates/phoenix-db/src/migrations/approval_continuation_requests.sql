CREATE TABLE approval_continuation_requests (
    conversation_id TEXT PRIMARY KEY REFERENCES conversations(id) ON DELETE CASCADE,
    operation_id TEXT NOT NULL CHECK (trim(operation_id) <> ''),
    created_at_us INTEGER NOT NULL
        CHECK (typeof(created_at_us) = 'integer' AND created_at_us >= 0)
);

DROP TRIGGER automatic_continuation_admissions_validate_insert;
CREATE TRIGGER automatic_continuation_admissions_validate_insert
BEFORE INSERT ON automatic_continuation_admissions
FOR EACH ROW WHEN NOT EXISTS (
    SELECT 1
    FROM conversations predecessor
    JOIN product_conversations product
      ON product.id = predecessor.product_conversation_id
    JOIN messages summary
      ON summary.message_id = NEW.summary_message_id
     AND summary.conversation_id = predecessor.id
     AND summary.message_type = 'continuation'
    WHERE predecessor.id = NEW.predecessor_conversation_id
      AND predecessor.product_conversation_id = NEW.product_conversation_id
      AND predecessor.parent_conversation_id IS NULL
      AND predecessor.runtime_role IN ('user', 'coordinator')
      AND predecessor.state_kind = 'context_exhausted'
      AND predecessor.continued_in_conv_id IS NULL
      AND (
          product.auto_continue_on_context_exhaustion = 1
          OR EXISTS (
              SELECT 1 FROM approval_continuation_requests request
              WHERE request.conversation_id = predecessor.id
                AND request.operation_id = NEW.operation_id
          )
      )
      AND (
          product.kind = 'coordinator'
          OR (product.kind = 'ordinary' AND product.ordinary_lifecycle = 'open')
      )
)
BEGIN
    SELECT RAISE(ABORT, 'automatic continuation admission requires eligible opted-in or approved context exhaustion');
END;

DROP TRIGGER conversations_reject_continuation_change_during_close;
DROP TRIGGER conversations_reject_captured_work_scope_insert_after_close_settlement;

DROP TRIGGER conversations_reject_participant_insert_during_close;
CREATE TRIGGER conversations_reject_participant_insert_during_close
BEFORE INSERT ON conversations
WHEN NEW.product_conversation_id IS NOT NULL
 AND EXISTS (
      SELECT 1 FROM product_conversations product
      WHERE product.id = NEW.product_conversation_id
        AND product.kind = 'ordinary'
        AND product.ordinary_lifecycle = 'history'
 )
BEGIN
    SELECT RAISE(ABORT, 'non-writable ProductConversation rejects new aggregate participants');
END;
