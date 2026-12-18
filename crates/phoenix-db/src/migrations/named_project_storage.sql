CREATE TABLE named_projects (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(trim(id)) > 0),
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    archived INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0, 1)),
    created_at_us INTEGER NOT NULL CHECK (typeof(created_at_us) = 'integer' AND created_at_us >= 0)
);

CREATE TABLE named_project_roots (
    project_id TEXT NOT NULL REFERENCES named_projects(id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL CHECK (typeof(ordinal) = 'integer' AND ordinal >= 0),
    kind TEXT NOT NULL CHECK (kind IN ('git_checkout', 'directory')),
    location TEXT NOT NULL CHECK (length(trim(location)) > 0),
    PRIMARY KEY (project_id, ordinal)
) WITHOUT ROWID;
