CREATE TABLE suggest_capability (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    token TEXT NOT NULL CHECK (length(token) > 0),
    password_fingerprint TEXT NOT NULL
);

INSERT INTO suggest_capability (id, token, password_fingerprint)
SELECT 1, token.value, fingerprint.value
FROM app_settings AS token
JOIN app_settings AS fingerprint
    ON fingerprint.key = 'suggest_token_password_fingerprint'
WHERE token.key = 'suggest_token' AND length(token.value) > 0;

DELETE FROM app_settings
WHERE key IN ('suggest_token', 'suggest_token_password_fingerprint');
