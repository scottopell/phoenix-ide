CREATE TABLE managed_project_members (
    request_id TEXT PRIMARY KEY NOT NULL
        REFERENCES product_creation_projects(request_id) ON DELETE CASCADE
);
