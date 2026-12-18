CREATE TABLE project_workspace_composition_no_stage_cleanup (
    request_id TEXT NOT NULL PRIMARY KEY
        REFERENCES project_workspace_composition_authorities(request_id) ON DELETE CASCADE,
    completed INTEGER NOT NULL CHECK (completed IN (1))
);

CREATE TRIGGER project_workspace_composition_no_stage_cleanup_valid
BEFORE INSERT ON project_workspace_composition_no_stage_cleanup
WHEN NOT EXISTS (
    SELECT 1 FROM project_workspace_composition_authorities a
    WHERE a.request_id = NEW.request_id
) OR EXISTS (
    SELECT 1 FROM project_workspace_composition_stage_claims s
    WHERE s.request_id = NEW.request_id
)
BEGIN SELECT RAISE(ABORT, 'no-stage cleanup requires authority and no stage claim'); END;

CREATE TRIGGER project_workspace_composition_no_stage_cleanup_immutable
BEFORE UPDATE ON project_workspace_composition_no_stage_cleanup
BEGIN SELECT RAISE(ABORT, 'no-stage cleanup completion is immutable'); END;
