ALTER TABLE mcp_oauth_tokens ADD COLUMN gmail_desktop_management INTEGER NOT NULL DEFAULT 0
    CHECK (gmail_desktop_management = 0 OR (
        gmail_desktop_management = 1
        AND gmail_desktop_binding IS NOT NULL
        AND broker_rotation_state = 0
    ));
