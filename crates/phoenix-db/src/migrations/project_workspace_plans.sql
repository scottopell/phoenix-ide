CREATE TABLE project_workspace_plans (
    request_id TEXT PRIMARY KEY NOT NULL REFERENCES product_creation_jobs(request_id) ON DELETE CASCADE,
    project_id TEXT NOT NULL CHECK (length(trim(project_id)) > 0),
    owned_workspace_path TEXT,
    root_count INTEGER NOT NULL CHECK (root_count > 0)
) WITHOUT ROWID;

CREATE TABLE project_workspace_plan_roots (
    request_id TEXT NOT NULL REFERENCES project_workspace_plans(request_id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL CHECK (ordinal >= 0),
    exposure_path TEXT NOT NULL CHECK (length(trim(exposure_path)) > 0),
    managed_checkout_path TEXT,
    PRIMARY KEY (request_id, ordinal),
    FOREIGN KEY (request_id, ordinal)
        REFERENCES product_creation_project_roots(request_id, ordinal) ON DELETE RESTRICT
) WITHOUT ROWID;

CREATE TRIGGER project_workspace_plan_no_update BEFORE UPDATE ON project_workspace_plans
BEGIN SELECT RAISE(ABORT, 'Project workspace plan is immutable'); END;

CREATE TRIGGER project_workspace_plan_no_direct_delete BEFORE DELETE ON project_workspace_plans
WHEN EXISTS (SELECT 1 FROM product_creation_jobs WHERE request_id = OLD.request_id)
BEGIN SELECT RAISE(ABORT, 'Project workspace plan belongs to a retained job'); END;

CREATE TRIGGER project_workspace_plan_no_replace BEFORE INSERT ON project_workspace_plans
WHEN EXISTS (SELECT 1 FROM project_workspace_plans WHERE request_id = NEW.request_id)
BEGIN SELECT RAISE(ABORT, 'Project workspace plan already exists'); END;

CREATE TRIGGER project_workspace_plan_root_no_update BEFORE UPDATE ON project_workspace_plan_roots
BEGIN SELECT RAISE(ABORT, 'Project workspace plan roots are immutable'); END;

CREATE TRIGGER project_workspace_plan_root_no_extra_insert BEFORE INSERT ON project_workspace_plan_roots
WHEN NEW.ordinal <> (SELECT COUNT(*) FROM project_workspace_plan_roots WHERE request_id = NEW.request_id)
  OR NEW.ordinal >= (SELECT root_count FROM project_workspace_plans WHERE request_id = NEW.request_id)
BEGIN SELECT RAISE(ABORT, 'Project workspace plan roots must be inserted in ordinal order'); END;

CREATE TRIGGER project_workspace_plan_root_no_direct_delete BEFORE DELETE ON project_workspace_plan_roots
WHEN EXISTS (SELECT 1 FROM project_workspace_plans WHERE request_id = OLD.request_id)
BEGIN SELECT RAISE(ABORT, 'Project workspace plan roots belong to a retained plan'); END;
CREATE TRIGGER project_workspace_plan_capture_no_identity_update
BEFORE UPDATE OF request_id, ordinal, kind, configured_location, resolved_path,
                 identity_device, identity_file, identity_birth
ON product_creation_project_roots
WHEN EXISTS (
    SELECT 1 FROM project_workspace_plans
    WHERE request_id = OLD.request_id
)
BEGIN
    SELECT RAISE(ABORT, 'Project workspace plan capture is immutable');
END;
