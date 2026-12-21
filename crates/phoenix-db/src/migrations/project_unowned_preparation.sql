CREATE TABLE project_unowned_preparations (
    request_id TEXT PRIMARY KEY NOT NULL REFERENCES product_creation_projects(request_id) ON DELETE RESTRICT,
    destination TEXT NOT NULL UNIQUE,
    parent_identity TEXT NOT NULL,
    generation INTEGER NOT NULL,
    worker_id TEXT NOT NULL,
    claim_token TEXT NOT NULL,
    directory_identity TEXT,
    checkout_link_identity TEXT,
    shared_link_identity TEXT,
    CHECK ((directory_identity IS NULL AND checkout_link_identity IS NULL AND shared_link_identity IS NULL)
        OR (directory_identity IS NOT NULL AND checkout_link_identity IS NOT NULL AND shared_link_identity IS NOT NULL))
);

CREATE TRIGGER project_unowned_preparation_insert_guard
BEFORE INSERT ON project_unowned_preparations
WHEN NEW.directory_identity IS NOT NULL OR NEW.checkout_link_identity IS NOT NULL OR NEW.shared_link_identity IS NOT NULL OR NOT EXISTS (
    SELECT 1 FROM product_creation_jobs j
    JOIN product_creation_projects p ON p.request_id = j.request_id AND p.git_policy = 'direct'
    JOIN product_creation_project_roots g ON g.request_id = j.request_id AND g.ordinal = 0 AND g.kind = 'git_checkout'
    JOIN product_creation_project_roots s ON s.request_id = j.request_id AND s.ordinal = 1 AND s.kind = 'directory'
    WHERE j.request_id = NEW.request_id AND j.status = 'claimed'
      AND j.claim_generation = NEW.generation AND j.claim_worker_id = NEW.worker_id AND j.claim_token = NEW.claim_token
      AND (SELECT count(*) FROM product_creation_project_roots r WHERE r.request_id = j.request_id) = 2
      AND NOT EXISTS (SELECT 1 FROM product_creation_resource_reservations r WHERE r.request_id = j.request_id)
      AND NOT EXISTS (SELECT 1 FROM product_creation_project_root_starts r WHERE r.request_id = j.request_id)
      AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = j.request_id)
)
BEGIN SELECT RAISE(ABORT, 'invalid unowned preparation'); END;

CREATE TRIGGER project_unowned_preparation_no_delete
BEFORE DELETE ON project_unowned_preparations
BEGIN SELECT RAISE(ABORT, 'preserve unowned preparation'); END;

CREATE TRIGGER project_unowned_preparation_settle_once
BEFORE UPDATE ON project_unowned_preparations
WHEN NEW.request_id IS NOT OLD.request_id OR NEW.destination IS NOT OLD.destination
 OR NEW.parent_identity IS NOT OLD.parent_identity OR NEW.generation IS NOT OLD.generation
 OR NEW.worker_id IS NOT OLD.worker_id OR NEW.claim_token IS NOT OLD.claim_token
 OR OLD.directory_identity IS NOT NULL OR NEW.directory_identity IS NULL
BEGIN SELECT RAISE(ABORT, 'invalid unowned settlement'); END;

CREATE TRIGGER project_unowned_roots_preserve_update
BEFORE UPDATE ON product_creation_project_roots
WHEN EXISTS (SELECT 1 FROM project_unowned_preparations p WHERE p.request_id = OLD.request_id)
BEGIN SELECT RAISE(ABORT, 'preserve unowned roots'); END;
CREATE TRIGGER project_unowned_roots_preserve_delete
BEFORE DELETE ON product_creation_project_roots
WHEN EXISTS (SELECT 1 FROM project_unowned_preparations p WHERE p.request_id = OLD.request_id)
BEGIN SELECT RAISE(ABORT, 'preserve unowned roots'); END;

CREATE TRIGGER project_unowned_roots_preserve_insert
BEFORE INSERT ON product_creation_project_roots
WHEN EXISTS (SELECT 1 FROM project_unowned_preparations p WHERE p.request_id = NEW.request_id)
BEGIN SELECT RAISE(ABORT, 'preserve unowned roots'); END;
CREATE TRIGGER project_unowned_roots_preserve_move
BEFORE UPDATE ON product_creation_project_roots
WHEN EXISTS (SELECT 1 FROM project_unowned_preparations p WHERE p.request_id = NEW.request_id)
BEGIN SELECT RAISE(ABORT, 'preserve unowned roots'); END;
