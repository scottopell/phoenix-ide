CREATE TABLE product_creation_source_identities (
    request_id TEXT PRIMARY KEY NOT NULL REFERENCES product_creation_jobs(request_id) ON DELETE CASCADE,
    source_root TEXT NOT NULL CHECK(length(source_root) > 0),
    checkout_identity TEXT NOT NULL CHECK(length(checkout_identity) > 0),
    git_dir_identity TEXT NOT NULL CHECK(length(git_dir_identity) > 0),
    common_dir_identity TEXT NOT NULL CHECK(length(common_dir_identity) > 0)
);
CREATE TRIGGER product_creation_source_identity_immutable
BEFORE UPDATE ON product_creation_source_identities
BEGIN SELECT RAISE(ABORT, 'product creation source identity is immutable'); END;
