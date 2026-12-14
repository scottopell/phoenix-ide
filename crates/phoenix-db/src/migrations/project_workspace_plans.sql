-- The ordered plan is one value: it cannot be saved, replaced, or lost piecemeal.
CREATE TABLE project_workspace_plans (
    request_id TEXT PRIMARY KEY NOT NULL REFERENCES product_creation_jobs(request_id) ON DELETE CASCADE,
    plan_json TEXT NOT NULL CHECK (json_valid(plan_json))
) WITHOUT ROWID;

CREATE TRIGGER project_workspace_plan_no_update BEFORE UPDATE ON project_workspace_plans
BEGIN SELECT RAISE(ABORT, 'Project workspace plan is immutable'); END;

-- SQLite removes the parent before applying ON DELETE CASCADE.
CREATE TRIGGER project_workspace_plan_no_direct_delete BEFORE DELETE ON project_workspace_plans
WHEN EXISTS (SELECT 1 FROM product_creation_jobs WHERE request_id = OLD.request_id)
BEGIN SELECT RAISE(ABORT, 'Project workspace plan belongs to a retained job'); END;

-- REPLACE can skip DELETE triggers when recursive_triggers is OFF.
CREATE TRIGGER project_workspace_plan_no_replace BEFORE INSERT ON project_workspace_plans
WHEN EXISTS (SELECT 1 FROM project_workspace_plans WHERE request_id = NEW.request_id)
BEGIN SELECT RAISE(ABORT, 'Project workspace plan already exists'); END;
