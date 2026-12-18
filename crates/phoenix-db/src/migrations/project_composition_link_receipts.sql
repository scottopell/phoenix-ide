CREATE TABLE project_workspace_composition_link_receipts (
    request_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL CHECK (ordinal >= 0),
    plan_fingerprint TEXT NOT NULL CHECK (length(plan_fingerprint) = 64),
    stage_device TEXT NOT NULL CHECK (length(trim(stage_device)) > 0),
    stage_file TEXT NOT NULL CHECK (length(trim(stage_file)) > 0),
    stage_birth TEXT NOT NULL CHECK (length(trim(stage_birth)) > 0),
    entry_path TEXT NOT NULL CHECK (length(trim(entry_path)) > 0),
    target_path TEXT NOT NULL CHECK (length(trim(target_path)) > 0),
    link_device TEXT NOT NULL CHECK (length(trim(link_device)) > 0),
    link_file TEXT NOT NULL CHECK (length(trim(link_file)) > 0),
    link_birth TEXT NOT NULL CHECK (length(trim(link_birth)) > 0),
    authorization_token TEXT NOT NULL UNIQUE,
    PRIMARY KEY (request_id, ordinal),
    FOREIGN KEY (request_id, ordinal)
        REFERENCES project_workspace_plan_roots(request_id, ordinal) ON DELETE CASCADE
) WITHOUT ROWID;

CREATE TABLE project_workspace_composition_link_authorizations (
    request_id TEXT NOT NULL,
    authorization_token TEXT NOT NULL UNIQUE CHECK (length(authorization_token) = 36),
    ordinal INTEGER NOT NULL CHECK (ordinal >= 0),
    plan_fingerprint TEXT NOT NULL CHECK (length(plan_fingerprint) = 64),
    stage_device TEXT NOT NULL CHECK (length(trim(stage_device)) > 0),
    stage_file TEXT NOT NULL CHECK (length(trim(stage_file)) > 0),
    stage_birth TEXT NOT NULL CHECK (length(trim(stage_birth)) > 0),
    entry_path TEXT NOT NULL CHECK (length(trim(entry_path)) > 0),
    target_path TEXT NOT NULL CHECK (length(trim(target_path)) > 0),
    prefix_count INTEGER NOT NULL CHECK (prefix_count = ordinal),
    prefix_fingerprint TEXT NOT NULL CHECK (length(prefix_fingerprint) = 64),
    consumed INTEGER NOT NULL DEFAULT 0 CHECK (consumed IN (0, 1)),
    PRIMARY KEY (request_id, ordinal),
    FOREIGN KEY (request_id, ordinal)
        REFERENCES project_workspace_plan_roots(request_id, ordinal) ON DELETE CASCADE
) WITHOUT ROWID;

CREATE TRIGGER project_workspace_composition_link_authorization_valid
BEFORE INSERT ON project_workspace_composition_link_authorizations
WHEN NOT EXISTS (
    SELECT 1 FROM project_workspace_composition_authorities a
    JOIN project_workspace_composition_stage_claims s USING (request_id)
    WHERE a.request_id = NEW.request_id AND a.plan_fingerprint = NEW.plan_fingerprint
      AND s.stage_device = NEW.stage_device AND s.stage_file = NEW.stage_file
      AND s.stage_birth = NEW.stage_birth AND s.cleanup_intent = 0
      AND s.cleanup_completed = 0 AND s.install_authorized = 0
) OR NEW.prefix_count <> (
    SELECT COUNT(*) FROM project_workspace_composition_link_receipts p
    WHERE p.request_id = NEW.request_id
)
BEGIN SELECT RAISE(ABORT, 'link authorization requires live pre-install stage and exact receipt prefix'); END;

CREATE TRIGGER project_workspace_composition_link_authorization_immutable
BEFORE UPDATE ON project_workspace_composition_link_authorizations
WHEN OLD.consumed <> 0 OR NEW.consumed <> 1
  OR OLD.request_id <> NEW.request_id OR OLD.authorization_token <> NEW.authorization_token
  OR OLD.ordinal <> NEW.ordinal OR OLD.plan_fingerprint <> NEW.plan_fingerprint
  OR OLD.stage_device <> NEW.stage_device OR OLD.stage_file <> NEW.stage_file
  OR OLD.stage_birth <> NEW.stage_birth OR OLD.entry_path <> NEW.entry_path
  OR OLD.target_path <> NEW.target_path OR OLD.prefix_count <> NEW.prefix_count
  OR OLD.prefix_fingerprint <> NEW.prefix_fingerprint
BEGIN SELECT RAISE(ABORT, 'link authorization is immutable except one-time consumption'); END;

CREATE TRIGGER project_workspace_composition_link_authorization_no_replacement
BEFORE INSERT ON project_workspace_composition_link_authorizations
WHEN EXISTS (SELECT 1 FROM project_workspace_composition_link_authorizations
             WHERE request_id = NEW.request_id AND ordinal = NEW.ordinal)
BEGIN SELECT RAISE(ABORT, 'link authorization cannot be replaced'); END;

CREATE TRIGGER project_workspace_composition_link_authorization_no_delete
BEFORE DELETE ON project_workspace_composition_link_authorizations
WHEN EXISTS (
    SELECT 1 FROM project_workspace_plan_roots
    WHERE request_id = OLD.request_id AND ordinal = OLD.ordinal
)
BEGIN SELECT RAISE(ABORT, 'link authorization belongs to a retained plan root'); END;

CREATE TRIGGER project_workspace_composition_link_receipt_valid
BEFORE INSERT ON project_workspace_composition_link_receipts
WHEN NOT EXISTS (
    SELECT 1 FROM project_workspace_composition_link_authorizations x
    WHERE x.request_id = NEW.request_id AND x.ordinal = NEW.ordinal
      AND x.plan_fingerprint = NEW.plan_fingerprint
      AND x.stage_device = NEW.stage_device AND x.stage_file = NEW.stage_file
      AND x.stage_birth = NEW.stage_birth AND x.entry_path = NEW.entry_path
      AND x.target_path = NEW.target_path AND x.authorization_token = NEW.authorization_token
      AND x.prefix_count = (SELECT COUNT(*) FROM project_workspace_composition_link_receipts p
                            WHERE p.request_id = NEW.request_id)
      AND x.prefix_count = NEW.ordinal
      AND x.consumed = 0
)
BEGIN SELECT RAISE(ABORT, 'Project composition link receipt requires exact stage authority or authorization'); END;

CREATE TRIGGER project_workspace_composition_link_receipt_contiguous_prefix
BEFORE INSERT ON project_workspace_composition_link_receipts
WHEN NEW.ordinal != (
    SELECT COUNT(*) FROM project_workspace_composition_link_receipts
    WHERE request_id = NEW.request_id
)
BEGIN SELECT RAISE(ABORT, 'Project composition link receipts must be inserted as a contiguous prefix'); END;

CREATE TRIGGER project_workspace_composition_link_receipt_immutable
BEFORE UPDATE ON project_workspace_composition_link_receipts
BEGIN SELECT RAISE(ABORT, 'Project composition link receipt is immutable'); END;

CREATE TRIGGER project_workspace_composition_link_receipt_no_direct_delete
BEFORE DELETE ON project_workspace_composition_link_receipts
WHEN EXISTS (
    SELECT 1 FROM project_workspace_plan_roots
    WHERE request_id = OLD.request_id AND ordinal = OLD.ordinal
)
BEGIN SELECT RAISE(ABORT, 'Project composition link receipt belongs to a retained plan root'); END;

CREATE TRIGGER project_workspace_composition_link_receipt_no_replacement
BEFORE INSERT ON project_workspace_composition_link_receipts
WHEN EXISTS (
    SELECT 1 FROM project_workspace_composition_link_receipts
    WHERE request_id = NEW.request_id AND ordinal = NEW.ordinal
)
BEGIN SELECT RAISE(ABORT, 'Project composition link receipt cannot be replaced'); END;
