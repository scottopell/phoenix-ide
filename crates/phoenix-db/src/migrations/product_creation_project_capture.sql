CREATE TABLE product_creation_projects (
    request_id TEXT PRIMARY KEY NOT NULL REFERENCES product_creation_jobs(request_id) ON DELETE CASCADE,
    project_id TEXT NOT NULL REFERENCES named_projects(id) ON DELETE RESTRICT,
    git_policy TEXT CHECK (git_policy IS NULL OR git_policy IN ('managed_worktree', 'use_this_checkout'))
);

CREATE TABLE product_creation_project_roots (
    request_id TEXT NOT NULL REFERENCES product_creation_projects(request_id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL CHECK (ordinal >= 0),
    kind TEXT NOT NULL CHECK (kind IN ('git_checkout', 'directory')),
    configured_location TEXT NOT NULL CHECK (length(trim(configured_location)) > 0),
    resolved_path TEXT NOT NULL CHECK (length(trim(resolved_path)) > 0),
    identity_device TEXT NOT NULL,
    identity_file TEXT NOT NULL,
    identity_birth TEXT NOT NULL,
    exact_checkout_oid TEXT CHECK (exact_checkout_oid IS NULL OR (typeof(exact_checkout_oid) = 'text' AND length(exact_checkout_oid) IN (40, 64) AND exact_checkout_oid NOT GLOB '*[^0-9a-f]*')),
    logical_base TEXT CHECK (logical_base IS NULL OR (typeof(logical_base) = 'text' AND length(trim(logical_base)) > 0)),
    freshness TEXT CHECK (freshness IS NULL OR freshness = 'fresh'),
    PRIMARY KEY (request_id, ordinal),
    CHECK ((exact_checkout_oid IS NULL AND logical_base IS NULL AND freshness IS NULL)
        OR (exact_checkout_oid IS NOT NULL AND logical_base IS NOT NULL AND freshness IS NOT NULL AND freshness = 'fresh'))
) WITHOUT ROWID;

CREATE TABLE product_creation_project_realized_roots (
    reservation_id TEXT PRIMARY KEY NOT NULL REFERENCES product_creation_resource_reservations(id) ON DELETE RESTRICT,
    identity_device TEXT NOT NULL CHECK (length(identity_device) > 0),
    identity_file TEXT NOT NULL CHECK (length(identity_file) > 0),
    identity_birth TEXT NOT NULL CHECK (length(identity_birth) > 0)
);

CREATE TABLE project_managed_scope_bindings (
    work_scope_id TEXT PRIMARY KEY REFERENCES work_scopes(id) ON DELETE RESTRICT,
    product_conversation_id TEXT NOT NULL REFERENCES product_conversations(id) ON DELETE RESTRICT,
    request_id TEXT NOT NULL UNIQUE REFERENCES product_creation_projects(request_id) ON DELETE RESTRICT,
    UNIQUE(work_scope_id, request_id)
);
CREATE TABLE project_managed_scope_roots (
    work_scope_id TEXT NOT NULL,
    request_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    PRIMARY KEY(work_scope_id, ordinal),
    FOREIGN KEY(work_scope_id, request_id) REFERENCES project_managed_scope_bindings(work_scope_id, request_id) ON DELETE RESTRICT,
    FOREIGN KEY(request_id, ordinal) REFERENCES product_creation_project_roots(request_id, ordinal) ON DELETE RESTRICT
);
CREATE TRIGGER project_managed_binding_immutable_update BEFORE UPDATE ON project_managed_scope_bindings BEGIN
    SELECT RAISE(ABORT, 'Project managed scope binding is immutable');
END;
CREATE TRIGGER project_managed_binding_immutable_delete BEFORE DELETE ON project_managed_scope_bindings BEGIN
    SELECT RAISE(ABORT, 'Project managed scope binding is durable');
END;
CREATE TRIGGER project_managed_roots_immutable_update BEFORE UPDATE ON project_managed_scope_roots BEGIN
    SELECT RAISE(ABORT, 'Project managed scope roots are immutable');
END;
CREATE TRIGGER project_managed_roots_immutable_delete BEFORE DELETE ON project_managed_scope_roots BEGIN
    SELECT RAISE(ABORT, 'Project managed scope roots are durable');
END;
CREATE TRIGGER project_managed_owner_no_delete BEFORE DELETE ON product_conversation_work_scopes
WHEN EXISTS (SELECT 1 FROM project_managed_scope_bindings b WHERE b.work_scope_id = OLD.work_scope_id)
BEGIN SELECT RAISE(ABORT, 'Project managed scope owner is durable'); END;
CREATE TRIGGER project_managed_owner_no_update BEFORE UPDATE ON product_conversation_work_scopes
WHEN EXISTS (SELECT 1 FROM project_managed_scope_bindings b WHERE b.work_scope_id = OLD.work_scope_id)
BEGIN SELECT RAISE(ABORT, 'Project managed scope owner is durable'); END;
CREATE TRIGGER project_managed_repair_no_insert BEFORE INSERT ON product_conversation_work_scope_repairs
WHEN EXISTS (SELECT 1 FROM project_managed_scope_bindings b WHERE b.work_scope_id = NEW.work_scope_id)
BEGIN SELECT RAISE(ABORT, 'Project managed scope cannot enter repair'); END;
CREATE TRIGGER project_managed_missing_owner_no_insert BEFORE INSERT ON product_conversation_work_scope_missing_owners
WHEN EXISTS (SELECT 1 FROM project_managed_scope_bindings b WHERE b.work_scope_id = NEW.work_scope_id)
BEGIN SELECT RAISE(ABORT, 'Project managed scope cannot lose owner'); END;
CREATE TRIGGER project_managed_coordinator_no_insert BEFORE INSERT ON coordinator_work_scope
WHEN EXISTS (SELECT 1 FROM project_managed_scope_bindings b WHERE b.work_scope_id = NEW.work_scope_id)
BEGIN SELECT RAISE(ABORT, 'Project managed scope cannot become Coordinator home'); END;
CREATE TRIGGER project_managed_coordinator_no_update BEFORE UPDATE OF work_scope_id ON coordinator_work_scope
WHEN EXISTS (SELECT 1 FROM project_managed_scope_bindings b WHERE b.work_scope_id = NEW.work_scope_id)
BEGIN SELECT RAISE(ABORT, 'Project managed scope cannot become Coordinator home'); END;
CREATE TRIGGER project_managed_conversation_insert BEFORE INSERT ON conversations
WHEN EXISTS (SELECT 1 FROM project_managed_scope_bindings b JOIN work_scopes s ON s.id = b.work_scope_id
 WHERE b.work_scope_id = NEW.work_scope_id AND (NEW.product_conversation_id IS NOT b.product_conversation_id OR NEW.runtime_role = 'coordinator' OR s.lifecycle <> 'active'))
BEGIN SELECT RAISE(ABORT, 'Project managed scope rejects foreign or retired attachment'); END;
CREATE TRIGGER project_managed_conversation_update BEFORE UPDATE OF work_scope_id, product_conversation_id, runtime_role ON conversations
WHEN EXISTS (SELECT 1 FROM project_managed_scope_bindings b JOIN work_scopes s ON s.id = b.work_scope_id
 WHERE b.work_scope_id = NEW.work_scope_id AND (NEW.product_conversation_id IS NOT b.product_conversation_id OR NEW.runtime_role = 'coordinator' OR s.lifecycle <> 'active'))
BEGIN SELECT RAISE(ABORT, 'Project managed scope rejects foreign or retired attachment'); END;
CREATE TRIGGER project_managed_roots_insert_guard BEFORE INSERT ON project_managed_scope_roots
WHEN NOT EXISTS (SELECT 1 FROM project_managed_scope_bindings b JOIN product_creation_project_roots r ON r.request_id = b.request_id
 WHERE b.work_scope_id = NEW.work_scope_id AND b.request_id = NEW.request_id AND r.ordinal = NEW.ordinal AND r.kind = 'git_checkout')
BEGIN SELECT RAISE(ABORT, 'invalid Project managed root binding'); END;
CREATE TRIGGER project_managed_capture_no_delete BEFORE DELETE ON product_creation_project_roots
WHEN EXISTS (SELECT 1 FROM project_managed_scope_bindings b WHERE b.request_id = OLD.request_id)
BEGIN SELECT RAISE(ABORT, 'bound Project root is durable'); END;
CREATE TRIGGER project_managed_capture_no_identity_update BEFORE UPDATE OF request_id, ordinal, kind, configured_location, resolved_path, identity_device, identity_file, identity_birth ON product_creation_project_roots
WHEN EXISTS (SELECT 1 FROM project_managed_scope_bindings b WHERE b.request_id = OLD.request_id)
BEGIN SELECT RAISE(ABORT, 'bound Project root identity is immutable'); END;
CREATE TRIGGER project_managed_capture_no_insert BEFORE INSERT ON product_creation_project_roots
WHEN EXISTS (SELECT 1 FROM project_managed_scope_bindings b WHERE b.request_id = NEW.request_id)
BEGIN SELECT RAISE(ABORT, 'bound Project root set is immutable'); END;
CREATE TRIGGER project_managed_retired_no_revive BEFORE UPDATE OF lifecycle ON work_scopes
WHEN OLD.lifecycle = 'retired' AND NEW.lifecycle <> 'retired' AND EXISTS (SELECT 1 FROM project_managed_scope_bindings b WHERE b.work_scope_id = OLD.id)
BEGIN SELECT RAISE(ABORT, 'Project managed scope retirement is permanent'); END;
CREATE TRIGGER project_managed_repair_no_update BEFORE UPDATE OF work_scope_id ON product_conversation_work_scope_repairs
WHEN EXISTS (SELECT 1 FROM project_managed_scope_bindings b WHERE b.work_scope_id = NEW.work_scope_id)
BEGIN SELECT RAISE(ABORT, 'Project managed scope cannot enter repair'); END;
CREATE TRIGGER project_managed_missing_owner_no_update BEFORE UPDATE OF work_scope_id ON product_conversation_work_scope_missing_owners
WHEN EXISTS (SELECT 1 FROM project_managed_scope_bindings b WHERE b.work_scope_id = NEW.work_scope_id)
BEGIN SELECT RAISE(ABORT, 'Project managed scope cannot lose owner'); END;
CREATE TRIGGER project_managed_owner_no_foreign_insert BEFORE INSERT ON product_conversation_work_scopes
WHEN EXISTS (SELECT 1 FROM project_managed_scope_bindings b WHERE b.work_scope_id = NEW.work_scope_id AND b.product_conversation_id <> NEW.product_conversation_id)
BEGIN SELECT RAISE(ABORT, 'Project managed scope owner is durable'); END;
