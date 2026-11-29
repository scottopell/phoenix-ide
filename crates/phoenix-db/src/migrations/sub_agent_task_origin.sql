-- A sub-agent conversation's opening task carries its own input origin.
PRAGMA writable_schema = ON;
UPDATE sqlite_schema
SET sql = replace(sql, '''scheduled_reminder'', ''coordinator_question_reply''))',
                  '''scheduled_reminder'', ''coordinator_question_reply'', ''sub_agent_task''))')
WHERE type = 'table' AND name IN ('messages', 'steering_messages', 'durable_turns');
UPDATE sqlite_schema
SET sql = replace(sql, 'origin_kind IN (''unknown_historical'',''user_api'',''system_generated'',''coordinator_question_reply''))',
                  'origin_kind IN (''unknown_historical'',''user_api'',''system_generated'',''coordinator_question_reply'',''sub_agent_task''))')
WHERE type = 'table' AND name = 'coordinator_watch_ending_evidence';
PRAGMA writable_schema = RESET;

-- Lost provenance, not true absence: openings were stored as system_generated.
-- The opening is the sequence-1 user message of a conversation registered as a
-- sub-agent run, inserted in the same transaction as that run.
UPDATE messages
SET origin_kind = 'sub_agent_task'
WHERE origin_kind = 'system_generated'
  AND message_type = 'user'
  AND sequence_id = 1
  AND conversation_id IN (SELECT child_conversation_id FROM sub_agent_runs);
