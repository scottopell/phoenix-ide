CREATE TABLE private_managed_compositions (
    request_id TEXT PRIMARY KEY NOT NULL REFERENCES product_creation_projects(request_id) ON DELETE RESTRICT,
    destination TEXT NOT NULL UNIQUE CHECK(length(destination) > 0),
    parent_identity TEXT NOT NULL CHECK(length(parent_identity) > 0),
    generation INTEGER NOT NULL,
    worker_id TEXT NOT NULL,
    claim_token TEXT NOT NULL,
    directory_identity TEXT CHECK(directory_identity IS NULL OR length(directory_identity) > 0),
    link_generation INTEGER,
    link_worker_id TEXT,
    link_claim_token TEXT,
    shared_link_identity TEXT CHECK(shared_link_identity IS NULL OR length(shared_link_identity) > 0),
    CHECK((link_generation IS NULL AND link_worker_id IS NULL AND link_claim_token IS NULL) OR
          (link_generation IS NOT NULL AND link_worker_id IS NOT NULL AND link_claim_token IS NOT NULL AND directory_identity IS NOT NULL)),
    CHECK(shared_link_identity IS NULL OR link_generation IS NOT NULL)
);
CREATE TRIGGER private_managed_composition_no_replace BEFORE INSERT ON private_managed_compositions
WHEN EXISTS (SELECT 1 FROM private_managed_compositions p WHERE p.request_id = NEW.request_id OR p.destination = NEW.destination)
BEGIN SELECT RAISE(ABORT, 'private composition already reserved'); END;
CREATE TRIGGER private_managed_composition_no_delete BEFORE DELETE ON private_managed_compositions
BEGIN SELECT RAISE(ABORT, 'private composition reservation is durable'); END;
CREATE TRIGGER private_managed_composition_fixed BEFORE UPDATE ON private_managed_compositions
WHEN NEW.request_id IS NOT OLD.request_id OR NEW.destination IS NOT OLD.destination
 OR NEW.parent_identity IS NOT OLD.parent_identity OR NEW.generation IS NOT OLD.generation
 OR NEW.worker_id IS NOT OLD.worker_id OR NEW.claim_token IS NOT OLD.claim_token
 OR (OLD.directory_identity IS NOT NULL AND NEW.directory_identity IS NOT OLD.directory_identity)
 OR (OLD.link_generation IS NOT NULL AND (NEW.link_generation IS NOT OLD.link_generation OR NEW.link_worker_id IS NOT OLD.link_worker_id OR NEW.link_claim_token IS NOT OLD.link_claim_token))
 OR (OLD.shared_link_identity IS NOT NULL AND NEW.shared_link_identity IS NOT OLD.shared_link_identity)
BEGIN SELECT RAISE(ABORT, 'private composition identity is immutable'); END;
CREATE TRIGGER private_managed_composition_capture_insert BEFORE INSERT ON product_creation_project_roots
WHEN EXISTS (SELECT 1 FROM private_managed_compositions p WHERE p.request_id = NEW.request_id)
BEGIN SELECT RAISE(ABORT, 'private composition capture is immutable'); END;
CREATE TRIGGER private_managed_composition_capture_update BEFORE UPDATE ON product_creation_project_roots
WHEN EXISTS (SELECT 1 FROM private_managed_compositions p WHERE p.request_id IN (OLD.request_id, NEW.request_id))
BEGIN SELECT RAISE(ABORT, 'private composition capture is immutable'); END;
CREATE TRIGGER private_managed_composition_capture_delete BEFORE DELETE ON product_creation_project_roots
WHEN EXISTS (SELECT 1 FROM private_managed_compositions p WHERE p.request_id = OLD.request_id)
BEGIN SELECT RAISE(ABORT, 'private composition capture is durable'); END;
CREATE TRIGGER private_managed_composition_policy_update BEFORE UPDATE ON product_creation_projects
WHEN EXISTS (SELECT 1 FROM private_managed_compositions p WHERE p.request_id IN (OLD.request_id, NEW.request_id))
BEGIN SELECT RAISE(ABORT, 'private composition policy is immutable'); END;
CREATE TRIGGER private_managed_composition_policy_replace BEFORE INSERT ON product_creation_projects
WHEN EXISTS (SELECT 1 FROM private_managed_compositions p WHERE p.request_id = NEW.request_id)
BEGIN SELECT RAISE(ABORT, 'private composition policy is immutable'); END;
CREATE TRIGGER private_managed_composition_policy_delete BEFORE DELETE ON product_creation_projects
WHEN EXISTS (SELECT 1 FROM private_managed_compositions p WHERE p.request_id = OLD.request_id)
BEGIN SELECT RAISE(ABORT, 'private composition policy is durable'); END;
