CREATE TABLE mcp_oauth_tokens_with_lineage (
    server_name TEXT PRIMARY KEY,
    resource_uri TEXT NOT NULL,
    scopes TEXT NOT NULL,
    access_token TEXT NOT NULL,
    refresh_token TEXT,
    expires_at INTEGER NOT NULL,
    loopback_registration_id INTEGER REFERENCES mcp_oauth_loopback_registrations(id),
    grant_id BLOB NOT NULL UNIQUE CHECK (typeof(grant_id) = 'blob' AND length(grant_id) = 16)
);

INSERT INTO mcp_oauth_tokens_with_lineage
    (server_name, resource_uri, scopes, access_token, refresh_token, expires_at,
     loopback_registration_id, grant_id)
SELECT server_name, resource_uri, scopes, access_token, refresh_token, expires_at,
       loopback_registration_id, randomblob(16)
FROM mcp_oauth_tokens;

DROP TABLE mcp_oauth_tokens;
ALTER TABLE mcp_oauth_tokens_with_lineage RENAME TO mcp_oauth_tokens;
