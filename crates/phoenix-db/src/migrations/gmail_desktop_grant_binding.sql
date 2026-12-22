ALTER TABLE mcp_oauth_tokens ADD COLUMN gmail_desktop_binding BLOB
    CHECK (
        gmail_desktop_binding IS NULL OR (
            typeof(gmail_desktop_binding) = 'blob'
            AND length(gmail_desktop_binding) = 32
            AND refresh_issuer IS NOT NULL
            AND refresh_endpoint IS NOT NULL
            AND refresh_client_id IS NOT NULL
            AND loopback_registration_id IS NULL
        )
    );
