CREATE TABLE project_workspace_composition_authorities (
    request_id TEXT PRIMARY KEY NOT NULL REFERENCES project_workspace_plans(request_id) ON DELETE CASCADE,
    product_conversation_id TEXT NOT NULL CHECK (length(trim(product_conversation_id)) > 0),
    workspace_path TEXT NOT NULL CHECK (length(trim(workspace_path)) > 0),
    plan_fingerprint TEXT NOT NULL CHECK (length(plan_fingerprint) = 64),
    ownership_token TEXT NOT NULL CHECK (length(trim(ownership_token)) > 0),
    parent_device TEXT NOT NULL CHECK (length(trim(parent_device)) > 0),
    parent_file TEXT NOT NULL CHECK (length(trim(parent_file)) > 0),
    parent_birth TEXT NOT NULL CHECK (length(trim(parent_birth)) > 0)
) WITHOUT ROWID;

CREATE TRIGGER project_workspace_composition_authority_no_update
BEFORE UPDATE ON project_workspace_composition_authorities
BEGIN SELECT RAISE(ABORT, 'Project composition authority is immutable'); END;

CREATE TRIGGER project_workspace_composition_authority_no_direct_delete
BEFORE DELETE ON project_workspace_composition_authorities
WHEN EXISTS (SELECT 1 FROM product_creation_jobs WHERE request_id = OLD.request_id)
BEGIN SELECT RAISE(ABORT, 'Project composition authority belongs to a retained job'); END;

CREATE TABLE project_workspace_composition_stage_claims (
    request_id TEXT PRIMARY KEY NOT NULL REFERENCES project_workspace_composition_authorities(request_id) ON DELETE CASCADE,
    stage_device TEXT NOT NULL CHECK (length(trim(stage_device)) > 0),
    stage_file TEXT NOT NULL CHECK (length(trim(stage_file)) > 0),
    stage_birth TEXT NOT NULL CHECK (length(trim(stage_birth)) > 0),
    install_authorized INTEGER NOT NULL DEFAULT 0 CHECK (install_authorized IN (0, 1))
) WITHOUT ROWID;

CREATE TRIGGER project_workspace_composition_stage_claim_no_update
BEFORE UPDATE ON project_workspace_composition_stage_claims
WHEN OLD.request_id <> NEW.request_id
  OR OLD.stage_device <> NEW.stage_device
  OR OLD.stage_file <> NEW.stage_file
  OR OLD.stage_birth <> NEW.stage_birth
  OR OLD.install_authorized > NEW.install_authorized
BEGIN SELECT RAISE(ABORT, 'Project composition stage claim identity is immutable'); END;

CREATE TRIGGER project_workspace_composition_stage_claim_no_direct_delete
BEFORE DELETE ON project_workspace_composition_stage_claims
WHEN EXISTS (SELECT 1 FROM product_creation_jobs WHERE request_id = OLD.request_id)
BEGIN SELECT RAISE(ABORT, 'Project composition stage claim belongs to a retained job'); END;
