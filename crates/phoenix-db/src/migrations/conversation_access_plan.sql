ALTER TABLE conversations ADD COLUMN access_plan TEXT
    CHECK (access_plan IS NULL OR length(trim(access_plan)) > 0);

UPDATE conversations
SET access_plan = (
    SELECT r.connection FROM sub_agent_execution_routes r
    WHERE r.conversation_id = conversations.id
)
WHERE id IN (SELECT conversation_id FROM sub_agent_execution_routes);

DROP TABLE sub_agent_execution_routes;

ALTER TABLE product_creation_jobs ADD COLUMN access_plan TEXT
    CHECK (access_plan IS NULL OR length(trim(access_plan)) > 0);

ALTER TABLE turn_usage ADD COLUMN access_plan TEXT
    CHECK (access_plan IS NULL OR length(trim(access_plan)) > 0);

ALTER TABLE llm_request_metrics ADD COLUMN access_plan TEXT
    CHECK (access_plan IS NULL OR length(trim(access_plan)) > 0);
