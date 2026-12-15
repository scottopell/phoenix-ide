ALTER TABLE project_workspace_composition_stage_claims
    ADD COLUMN cleanup_intent INTEGER NOT NULL DEFAULT 0 CHECK (cleanup_intent IN (0, 1));
ALTER TABLE project_workspace_composition_stage_claims
    ADD COLUMN cleanup_completed INTEGER NOT NULL DEFAULT 0 CHECK (cleanup_completed IN (0, 1));

DROP TRIGGER project_workspace_composition_stage_claim_no_update;
CREATE TRIGGER project_workspace_composition_stage_claim_no_update
BEFORE UPDATE ON project_workspace_composition_stage_claims
WHEN OLD.request_id <> NEW.request_id
  OR OLD.stage_device <> NEW.stage_device
  OR OLD.stage_file <> NEW.stage_file
  OR OLD.stage_birth <> NEW.stage_birth
  OR OLD.install_authorized > NEW.install_authorized
  OR OLD.cleanup_intent > NEW.cleanup_intent
  OR OLD.cleanup_completed > NEW.cleanup_completed
  OR NEW.cleanup_completed > NEW.cleanup_intent
BEGIN SELECT RAISE(ABORT, 'Project composition stage claim identity is immutable'); END;

CREATE TRIGGER project_workspace_composition_stage_claim_cleanup_state_valid
BEFORE INSERT ON project_workspace_composition_stage_claims
WHEN NEW.cleanup_completed > NEW.cleanup_intent
BEGIN SELECT RAISE(ABORT, 'Project composition cleanup completion requires intent'); END;
