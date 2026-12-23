CREATE TABLE product_creation_cleanup_evidence (
    reservation_id TEXT PRIMARY KEY NOT NULL REFERENCES product_creation_project_effect_admissions(reservation_id) ON DELETE CASCADE,
    repository_identity TEXT NOT NULL,
    resource_identity TEXT NOT NULL,
    ownership_token TEXT,
    source_root TEXT,
    source_checkout TEXT,
    source_git_dir TEXT,
    source_common_dir TEXT,
    target_checkout TEXT,
    target_git_dir TEXT,
    target_common_dir TEXT
);
