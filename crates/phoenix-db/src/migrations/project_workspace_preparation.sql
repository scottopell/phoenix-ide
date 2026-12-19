ALTER TABLE product_creation_project_roots ADD COLUMN directory_identity TEXT;
CREATE TABLE project_workspace_preparations (
    request_id TEXT PRIMARY KEY REFERENCES product_creation_projects(request_id) ON DELETE RESTRICT,
    reservation_id TEXT NOT NULL UNIQUE REFERENCES product_creation_project_physical_evidence(reservation_id) ON DELETE RESTRICT,
    destination TEXT NOT NULL UNIQUE CHECK(length(trim(destination)) > 0),
    parent_identity TEXT NOT NULL CHECK(length(parent_identity) > 0),
    generation INTEGER NOT NULL,
    worker_id TEXT NOT NULL,
    claim_token TEXT NOT NULL,
    directory_identity TEXT,
    CHECK(directory_identity IS NULL OR length(directory_identity) > 0)
);
CREATE TABLE project_workspace_preparation_roots (
    request_id TEXT NOT NULL REFERENCES project_workspace_preparations(request_id) ON DELETE RESTRICT,
    ordinal INTEGER NOT NULL,
    exposure TEXT NOT NULL CHECK(length(exposure) > 0 AND instr(exposure, '/') = 0),
    target_identity TEXT NOT NULL CHECK(length(target_identity) > 0),
    link_identity TEXT NOT NULL CHECK(length(link_identity) > 0),
    PRIMARY KEY(request_id, ordinal),
    UNIQUE(request_id, exposure),
    FOREIGN KEY(request_id, ordinal) REFERENCES product_creation_project_roots(request_id, ordinal) ON DELETE RESTRICT
) WITHOUT ROWID;
