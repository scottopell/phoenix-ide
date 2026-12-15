CREATE TABLE named_projects (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(trim(id)) > 0),
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    archived INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0, 1)),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE named_project_roots (
    project_id TEXT NOT NULL REFERENCES named_projects(id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL CHECK (ordinal >= 0),
    kind TEXT NOT NULL CHECK (kind IN ('git_checkout', 'directory')),
    location TEXT NOT NULL CHECK (length(trim(location)) > 0),
    PRIMARY KEY (project_id, ordinal)
) WITHOUT ROWID;
