CREATE TABLE ember_liveness_allowances (
    product_conversation_id TEXT PRIMARY KEY NOT NULL
        REFERENCES product_conversations(id) ON DELETE CASCADE,
    source_message_id TEXT NOT NULL CHECK (length(source_message_id) > 0),
    input_nonce TEXT NOT NULL UNIQUE CHECK (length(input_nonce) = 32),
    disposition TEXT NOT NULL CHECK (disposition IN ('available', 'done', 'waiting', 'spent', 'stopped', 'failed'))
) STRICT;

CREATE INDEX ember_liveness_conversation_product ON conversations(product_conversation_id);
CREATE INDEX ember_liveness_pending_remote_admission
    ON federation_remote_admissions(destination_instance_id, subscription_id, kind, after_cursor, through_cursor)
    WHERE accepted_transcript_id IS NULL AND suppression_reason IS NULL;
