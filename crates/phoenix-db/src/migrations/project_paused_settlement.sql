CREATE TABLE project_paused_settlements (
    request_id TEXT PRIMARY KEY NOT NULL,
    outcome TEXT NOT NULL CHECK (outcome IN ('accepted', 'successor')),
    successor_request_id TEXT UNIQUE,
    accepted_product_conversation_id TEXT,
    intent_fingerprint TEXT NOT NULL,
    CHECK ((outcome = 'successor') = (successor_request_id IS NOT NULL)),
    CHECK ((outcome = 'accepted') = (accepted_product_conversation_id IS NOT NULL)),
    CHECK (successor_request_id IS NULL OR (successor_request_id <> request_id AND length(successor_request_id) > 0)),
    CHECK (accepted_product_conversation_id IS NULL OR length(accepted_product_conversation_id) > 0)
);

CREATE TABLE project_successor_submissions (
    request_id TEXT PRIMARY KEY NOT NULL,
    intent_fingerprint TEXT NOT NULL
);

CREATE TRIGGER project_paused_settlement_fence
BEFORE INSERT ON product_creation_jobs
WHEN EXISTS (SELECT 1 FROM project_paused_settlements s
             WHERE s.request_id = NEW.request_id)
BEGIN
    SELECT RAISE(ABORT, 'settled project creation request');
END;

CREATE TABLE deleted_managed_project_requests (
    request_id TEXT PRIMARY KEY NOT NULL
);

CREATE TRIGGER remember_deleted_managed_project_request
BEFORE DELETE ON product_creation_jobs
WHEN EXISTS (SELECT 1 FROM managed_project_members WHERE request_id = OLD.request_id)
BEGIN
    INSERT OR IGNORE INTO deleted_managed_project_requests(request_id) VALUES (OLD.request_id);
END;

CREATE TRIGGER deleted_managed_project_request_fence
BEFORE INSERT ON product_creation_jobs
WHEN EXISTS (SELECT 1 FROM deleted_managed_project_requests WHERE request_id = NEW.request_id)
BEGIN
    SELECT RAISE(ABORT, 'deleted managed project creation request');
END;
