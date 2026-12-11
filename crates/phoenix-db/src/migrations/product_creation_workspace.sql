ALTER TABLE product_creation_jobs ADD COLUMN workspace TEXT NOT NULL DEFAULT 'managed_worktree'
    CHECK (workspace IN ('managed_worktree', 'use_this_checkout'));
