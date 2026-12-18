CREATE TABLE product_creation_projects (
    request_id TEXT PRIMARY KEY NOT NULL REFERENCES product_creation_jobs(request_id) ON DELETE CASCADE,
    project_id TEXT NOT NULL REFERENCES named_projects(id),
    git_policy TEXT NOT NULL CHECK (git_policy IN ('managed', 'direct'))
);

CREATE TABLE product_creation_project_roots (
    request_id TEXT NOT NULL REFERENCES product_creation_projects(request_id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL CHECK (typeof(ordinal) = 'integer' AND ordinal >= 0),
    kind TEXT NOT NULL CHECK (kind IN ('git_checkout', 'directory')),
    location TEXT NOT NULL CHECK (length(trim(location)) > 0),
    PRIMARY KEY (request_id, ordinal)
) WITHOUT ROWID;
