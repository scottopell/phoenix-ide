CREATE TABLE question_resolutions (
    ask_message_id TEXT PRIMARY KEY NOT NULL
        REFERENCES messages(message_id) ON DELETE CASCADE,
    conversation_id TEXT NOT NULL
        REFERENCES conversations(id) ON DELETE CASCADE,
    tool_use_id TEXT NOT NULL,
    outcome TEXT NOT NULL CHECK (outcome IN ('answered', 'dismissed')),
    resolution_message_id TEXT NOT NULL UNIQUE
        REFERENCES messages(message_id) ON DELETE CASCADE
) WITHOUT ROWID;

CREATE INDEX question_resolutions_conversation
    ON question_resolutions(conversation_id);
