CREATE TABLE mcp_oauth_loopback_registrations (
    id INTEGER PRIMARY KEY,
    auth_server TEXT NOT NULL,
    redirect_uri TEXT NOT NULL,
    client_id TEXT NOT NULL,
    client_secret TEXT,
    token_endpoint_auth_method TEXT NOT NULL,
    UNIQUE (auth_server, redirect_uri)
);

ALTER TABLE mcp_oauth_tokens ADD COLUMN loopback_registration_id INTEGER
    REFERENCES mcp_oauth_loopback_registrations(id);
