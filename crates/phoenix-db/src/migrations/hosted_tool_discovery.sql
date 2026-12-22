CREATE TABLE hosted_tool_discovery_results (
    conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    owner_message_id TEXT NOT NULL UNIQUE REFERENCES messages(message_id) ON DELETE CASCADE,
    PRIMARY KEY (conversation_id, owner_message_id)
);
CREATE TABLE hosted_tool_discovery_result_tools (
    owner_message_id TEXT NOT NULL REFERENCES hosted_tool_discovery_results(owner_message_id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL CHECK (ordinal >= 0),
    name TEXT NOT NULL CHECK (length(name) > 0),
    description TEXT NOT NULL,
    input_schema TEXT NOT NULL,
    defer_loading INTEGER NOT NULL CHECK (defer_loading IN (0, 1)),
    PRIMARY KEY (owner_message_id, ordinal),
    UNIQUE (owner_message_id, name)
);
CREATE TRIGGER hosted_tool_discovery_result_source
BEFORE INSERT ON hosted_tool_discovery_results
WHEN NOT EXISTS (
    SELECT 1 FROM messages
    WHERE message_id = NEW.owner_message_id
      AND conversation_id = NEW.conversation_id
      AND message_type = 'agent'
)
BEGIN SELECT RAISE(ABORT, 'hosted tool discovery result source mismatch'); END;
CREATE TRIGGER hosted_tool_discovery_result_immutable
BEFORE UPDATE ON hosted_tool_discovery_results
BEGIN SELECT RAISE(ABORT, 'hosted tool discovery result is immutable'); END;
CREATE TRIGGER hosted_tool_discovery_definition_immutable
BEFORE UPDATE ON hosted_tool_discovery_result_tools
BEGIN SELECT RAISE(ABORT, 'hosted tool discovery definition is immutable'); END;
