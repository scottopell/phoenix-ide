CREATE TABLE product_creation_worktree_identities (
    reservation_id TEXT PRIMARY KEY NOT NULL REFERENCES product_creation_resource_reservations(id) ON DELETE CASCADE,
    checkout_identity TEXT NOT NULL CHECK(length(checkout_identity) > 0),
    git_dir_identity TEXT NOT NULL CHECK(length(git_dir_identity) > 0),
    common_dir_identity TEXT NOT NULL CHECK(length(common_dir_identity) > 0)
);
CREATE TRIGGER product_creation_worktree_identity_immutable
BEFORE UPDATE ON product_creation_worktree_identities
BEGIN SELECT RAISE(ABORT, 'product creation worktree identity is immutable'); END;
