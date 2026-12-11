-- The unread native task approval receipt tables are replaced by one receipt
-- per Coordinator decision on a pending task proposal.
DROP TABLE native_task_approval_receipts;
DROP TABLE native_task_approval_source_calls;

CREATE TABLE task_proposal_decisions (
    source_instance_id TEXT NOT NULL CHECK (length(trim(source_instance_id)) > 0),
    source_transcript_id TEXT NOT NULL CHECK (length(trim(source_transcript_id)) > 0),
    source_message_id TEXT NOT NULL CHECK (length(trim(source_message_id)) > 0),
    source_tool_use_id TEXT NOT NULL CHECK (length(trim(source_tool_use_id)) > 0),
    request_sha256 BLOB NOT NULL
        CHECK (typeof(request_sha256) = 'blob' AND length(request_sha256) = 32),
    target_product_conversation_id TEXT NOT NULL
        CHECK (length(trim(target_product_conversation_id)) > 0),
    target_transcript_id TEXT NOT NULL
        REFERENCES conversations(id) ON DELETE CASCADE,
    proposal_message_id TEXT NOT NULL CHECK (length(trim(proposal_message_id)) > 0),
    proposal_tool_use_id TEXT NOT NULL CHECK (length(trim(proposal_tool_use_id)) > 0),
    body_sha256 TEXT NOT NULL CHECK (length(body_sha256) = 64),
    decision TEXT NOT NULL CHECK (decision IN ('approve', 'reject', 'request_changes')),
    claimed_at_us INTEGER NOT NULL
        CHECK (typeof(claimed_at_us) = 'integer' AND claimed_at_us >= 0),
    PRIMARY KEY (
        source_instance_id, source_transcript_id, source_message_id, source_tool_use_id
    ),
    UNIQUE (target_transcript_id, proposal_message_id, proposal_tool_use_id)
) WITHOUT ROWID;

-- One receipt per remote Coordinator tool call that answered a question. The
-- request fingerprint binds the call to its exact transcript, request and answers.
CREATE TABLE remote_question_answers (
    source_instance_id TEXT NOT NULL CHECK (length(trim(source_instance_id)) > 0),
    source_transcript_id TEXT NOT NULL CHECK (length(trim(source_transcript_id)) > 0),
    source_message_id TEXT NOT NULL CHECK (length(trim(source_message_id)) > 0),
    source_tool_use_id TEXT NOT NULL CHECK (length(trim(source_tool_use_id)) > 0),
    request_sha256 BLOB NOT NULL
        CHECK (typeof(request_sha256) = 'blob' AND length(request_sha256) = 32),
    target_transcript_id TEXT NOT NULL
        REFERENCES conversations(id) ON DELETE CASCADE,
    question_request_id TEXT NOT NULL CHECK (length(trim(question_request_id)) > 0),
    claimed_at_us INTEGER NOT NULL
        CHECK (typeof(claimed_at_us) = 'integer' AND claimed_at_us >= 0),
    PRIMARY KEY (
        source_instance_id, source_transcript_id, source_message_id, source_tool_use_id
    )
) WITHOUT ROWID;
