CREATE TABLE coordinator_identities (
    name TEXT NOT NULL PRIMARY KEY
        CHECK (length(name) BETWEEN 1 AND 64
            AND substr(name, 1, 1) GLOB '[a-z]'
            AND name NOT GLOB '*[^a-z0-9-]*'
            AND length(name) = length(CAST(name AS BLOB))),
    product_conversation_id TEXT NOT NULL UNIQUE REFERENCES product_conversations(id) ON DELETE RESTRICT
);

INSERT INTO coordinator_identities (name, product_conversation_id)
SELECT 'ember', product_conversation_id FROM conversations WHERE coordinator_head = 1;

CREATE TRIGGER coordinator_identities_validate_insert BEFORE INSERT ON coordinator_identities
WHEN NOT EXISTS (
    SELECT 1 FROM product_conversations
    WHERE id = NEW.product_conversation_id AND kind = 'coordinator'
) OR EXISTS (
    SELECT 1 FROM conversations WHERE product_conversation_id = NEW.product_conversation_id
) OR EXISTS (
    SELECT 1 FROM coordinator_identities
    WHERE name = NEW.name OR product_conversation_id = NEW.product_conversation_id
)
BEGIN
    SELECT RAISE(ABORT, 'Coordinator identity requires a new Coordinator product and is immutable');
END;
CREATE TRIGGER coordinator_identities_immutable_update BEFORE UPDATE ON coordinator_identities
BEGIN
    SELECT RAISE(ABORT, 'Coordinator identity is immutable');
END;
CREATE TRIGGER coordinator_identities_immutable_delete BEFORE DELETE ON coordinator_identities
BEGIN
    SELECT RAISE(ABORT, 'Coordinator identity is immutable');
END;

CREATE UNIQUE INDEX conversations_one_coordinator_leaf_per_product
ON conversations(product_conversation_id)
WHERE runtime_role = 'coordinator' AND parent_conversation_id IS NULL AND continued_in_conv_id IS NULL;

DROP TRIGGER coordinator_home_reconcile;
CREATE TRIGGER coordinator_home_reconcile AFTER INSERT ON coordinator_work_scope
BEGIN
    UPDATE conversations SET work_scope_id = NEW.work_scope_id
    WHERE runtime_role = 'coordinator' AND product_conversation_id = (
        SELECT product_conversation_id FROM coordinator_identities WHERE name = 'ember'
    );
END;

DROP TRIGGER conversations_role_scope_insert;
DROP TRIGGER conversations_role_scope_update;
CREATE TRIGGER conversations_role_scope_insert BEFORE INSERT ON conversations
WHEN NEW.runtime_role NOT IN ('user', 'sub_agent', 'coordinator')
  OR (NEW.runtime_role = 'user' AND NEW.work_scope_id IS NULL)
  OR (NEW.runtime_role <> 'coordinator' AND NEW.work_scope_id IN (SELECT work_scope_id FROM coordinator_work_scope))
  OR (NEW.runtime_role = 'coordinator' AND NEW.work_scope_id IS NOT (
        SELECT home.work_scope_id FROM coordinator_work_scope home
        JOIN coordinator_identities identity ON identity.name = 'ember'
        WHERE home.singleton = 1 AND identity.product_conversation_id = NEW.product_conversation_id
    ))
  OR (NEW.coordinator_head = 1 AND (NEW.runtime_role <> 'coordinator'
      OR NEW.continued_in_conv_id IS NOT NULL OR NOT EXISTS (
        SELECT 1 FROM coordinator_identities
        WHERE name = 'ember' AND product_conversation_id = NEW.product_conversation_id
    )))
  OR (NEW.runtime_role = 'sub_agent' AND EXISTS (
        SELECT 1 FROM coordinator_identities
        WHERE name <> 'ember' AND product_conversation_id = NEW.product_conversation_id
    ))
BEGIN
    SELECT RAISE(ABORT, 'invalid conversation runtime role/work scope');
END;
CREATE TRIGGER conversations_role_scope_update
BEFORE UPDATE OF runtime_role, work_scope_id, coordinator_head, continued_in_conv_id ON conversations
WHEN NEW.runtime_role NOT IN ('user', 'sub_agent', 'coordinator')
  OR (NEW.runtime_role = 'user' AND NEW.work_scope_id IS NULL)
  OR (NEW.runtime_role <> 'coordinator' AND NEW.work_scope_id IN (SELECT work_scope_id FROM coordinator_work_scope))
  OR (NEW.runtime_role = 'coordinator' AND NEW.work_scope_id IS NOT (
        SELECT home.work_scope_id FROM coordinator_work_scope home
        JOIN coordinator_identities identity ON identity.name = 'ember'
        WHERE home.singleton = 1 AND identity.product_conversation_id = NEW.product_conversation_id
    ))
  OR (NEW.coordinator_head = 1 AND (NEW.runtime_role <> 'coordinator'
      OR NEW.continued_in_conv_id IS NOT NULL OR NOT EXISTS (
        SELECT 1 FROM coordinator_identities
        WHERE name = 'ember' AND product_conversation_id = NEW.product_conversation_id
    )))
  OR (NEW.runtime_role = 'sub_agent' AND EXISTS (
        SELECT 1 FROM coordinator_identities
        WHERE name <> 'ember' AND product_conversation_id = NEW.product_conversation_id
    ))
BEGIN
    SELECT RAISE(ABORT, 'invalid conversation runtime role/work scope');
END;

-- The placement (conversation_id) follows a pending queue entry. Its exact client
-- retry address does not move. Earlier receipts do not have named owners.
ALTER TABLE steering_acceptance_receipts ADD COLUMN named_accepted_transcript_id TEXT REFERENCES conversations(id);
CREATE UNIQUE INDEX steering_named_acceptance_identity
    ON steering_acceptance_receipts(message_id) WHERE named_accepted_transcript_id IS NOT NULL;

CREATE TRIGGER steering_named_acceptance_identity_validate_insert BEFORE INSERT ON steering_acceptance_receipts
WHEN NEW.named_accepted_transcript_id IS NOT NULL AND (
    NEW.conversation_id <> NEW.named_accepted_transcript_id OR NEW.request_fingerprint IS NULL OR NOT EXISTS (
        SELECT 1 FROM conversations c
        JOIN coordinator_identities identity ON identity.product_conversation_id = c.product_conversation_id
        WHERE c.id = NEW.named_accepted_transcript_id AND identity.name <> 'ember'
          AND c.runtime_role = 'coordinator' AND c.parent_conversation_id IS NULL
          AND c.continued_in_conv_id IS NULL
    )
)
BEGIN
    SELECT RAISE(ABORT, 'invalid named Coordinator steering acceptance identity');
END;
CREATE TRIGGER steering_named_acceptance_identity_immutable_update
BEFORE UPDATE OF named_accepted_transcript_id, message_id, request_fingerprint ON steering_acceptance_receipts
WHEN (OLD.named_accepted_transcript_id IS NOT NULL OR NEW.named_accepted_transcript_id IS NOT NULL)
 AND (OLD.named_accepted_transcript_id IS NOT NEW.named_accepted_transcript_id
    OR OLD.message_id IS NOT NEW.message_id OR OLD.request_fingerprint IS NOT NEW.request_fingerprint)
BEGIN
    SELECT RAISE(ABORT, 'named Coordinator steering acceptance identity is immutable');
END;
