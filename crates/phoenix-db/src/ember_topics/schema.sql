CREATE TABLE ember_topic_settings (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    mode INTEGER NOT NULL CHECK (mode IN (0, 1, 2)),
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    owner_id TEXT,
    prefer_seed INTEGER NOT NULL DEFAULT 0 CHECK (prefer_seed IN (0, 1)),
    route_available INTEGER CHECK (route_available IN (0, 1))
) STRICT;
INSERT INTO ember_topic_settings(singleton, mode) VALUES (1, 0);

CREATE TABLE ember_topic_members (
    transcript_id TEXT PRIMARY KEY,
    generation INTEGER NOT NULL,
    ordinal INTEGER NOT NULL UNIQUE CHECK (ordinal >= 0)
) STRICT;

CREATE TABLE ember_topic_checkpoints (
    transcript_id TEXT NOT NULL REFERENCES ember_topic_members(transcript_id) ON DELETE CASCADE,
    lane INTEGER NOT NULL CHECK (lane IN (0, 1)),
    frozen_tail INTEGER,
    sequence INTEGER NOT NULL,
    message_id TEXT,
    part INTEGER,
    byte_offset INTEGER,
    digest TEXT,
    source_blocked INTEGER NOT NULL DEFAULT 0 CHECK (source_blocked IN (0, 1)),
    retry_at INTEGER,
    PRIMARY KEY (transcript_id, lane),
    CHECK ((lane = 0 AND frozen_tail IS NULL) OR (lane = 1 AND frozen_tail IS NOT NULL)),
    CHECK ((message_id IS NULL AND part IS NULL AND byte_offset IS NULL AND digest IS NULL)
           OR (message_id IS NOT NULL AND part IS NOT NULL AND part >= 0
               AND byte_offset IS NOT NULL AND byte_offset >= 0 AND digest IS NOT NULL))
) STRICT;

CREATE TABLE ember_topic_source_gaps (
    transcript_id TEXT NOT NULL REFERENCES ember_topic_members(transcript_id) ON DELETE CASCADE,
    sequence INTEGER NOT NULL,
    PRIMARY KEY (transcript_id, sequence)
) STRICT;

CREATE TABLE ember_topic_cards (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision > 0)
) STRICT;

CREATE TABLE ember_topic_claims (
    id INTEGER PRIMARY KEY,
    topic_id INTEGER NOT NULL REFERENCES ember_topic_cards(id) ON DELETE CASCADE,
    transcript_id TEXT NOT NULL REFERENCES ember_topic_members(transcript_id) ON DELETE CASCADE,
    message_id TEXT NOT NULL,
    sequence INTEGER NOT NULL,
    part INTEGER NOT NULL CHECK (part >= 0),
    byte_start INTEGER NOT NULL CHECK (byte_start >= 0),
    byte_end INTEGER NOT NULL CHECK (byte_end > byte_start),
    digest TEXT NOT NULL,
    kind INTEGER NOT NULL CHECK (kind BETWEEN 0 AND 6),
    text TEXT NOT NULL,
    UNIQUE (transcript_id, message_id, part, byte_start, byte_end, digest, kind)
) STRICT;
CREATE INDEX ember_topic_claims_by_topic ON ember_topic_claims(topic_id);

CREATE TABLE ember_topic_versions (
    claim_id INTEGER PRIMARY KEY REFERENCES ember_topic_claims(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    why_now TEXT NOT NULL,
    posture INTEGER NOT NULL CHECK (posture BETWEEN 0 AND 4)
) STRICT;

CREATE TABLE ember_topic_feedback (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    owner_id TEXT NOT NULL,
    transcript_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    part INTEGER NOT NULL CHECK (part >= 0),
    byte_start INTEGER NOT NULL CHECK (byte_start >= 0),
    byte_end INTEGER NOT NULL CHECK (byte_end > byte_start),
    digest TEXT NOT NULL,
    kind INTEGER NOT NULL CHECK (kind BETWEEN 0 AND 6),
    correction TEXT CHECK (correction IS NULL OR length(correction) BETWEEN 1 AND 300)
) STRICT;
CREATE INDEX ember_topic_feedback_by_anchor
    ON ember_topic_feedback(owner_id, transcript_id, message_id, part, byte_start, byte_end, digest, kind);

CREATE VIEW ember_topic_feedback_matches AS
    SELECT f.id, c.id AS claim_id, c.topic_id, f.correction
    FROM ember_topic_feedback AS f
    JOIN ember_topic_settings AS s ON s.owner_id = f.owner_id
    JOIN ember_topic_claims AS c
        USING (transcript_id, message_id, part, byte_start, byte_end, digest, kind);

CREATE VIEW ember_topic_heads AS
    WITH ordered AS (
        SELECT c.id AS claim_id, c.topic_id, c.text, v.title, v.why_now, v.posture,
               m.ordinal, c.sequence, c.part, c.byte_start, c.byte_end, c.kind,
               coalesce(max(CASE WHEN c.kind IN (0, 2) AND v.posture <> 4 THEN 1 ELSE 0 END)
                   OVER (PARTITION BY c.topic_id
                         ORDER BY m.ordinal DESC, c.sequence DESC, c.part DESC, c.byte_start DESC
                         GROUPS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING), 0) AS reopened
        FROM ember_topic_claims AS c
        JOIN ember_topic_members AS m USING (transcript_id)
        JOIN ember_topic_versions AS v ON v.claim_id = c.id
    ), heads AS (
        SELECT *, row_number() OVER (PARTITION BY topic_id
            ORDER BY (posture = 4 AND reopened = 0) DESC,
                     ordinal DESC, sequence DESC, part DESC, byte_start DESC, byte_end DESC, kind DESC) AS n
        FROM ordered
    )
    SELECT claim_id, topic_id, text, title, why_now, posture, ordinal, sequence, part, byte_start
    FROM heads WHERE n = 1;

CREATE TABLE ember_topic_attempts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    reserved_at INTEGER NOT NULL,
    lease_until INTEGER CHECK (lease_until IS NULL OR lease_until > reserved_at),
    input_bytes INTEGER NOT NULL CHECK (input_bytes BETWEEN 1 AND 24576),
    input_tokens INTEGER CHECK (input_tokens >= 0),
    output_tokens INTEGER CHECK (output_tokens >= 0)
) STRICT;
CREATE INDEX ember_topic_attempts_by_time ON ember_topic_attempts(reserved_at);
CREATE UNIQUE INDEX ember_topic_one_lease ON ember_topic_attempts((1)) WHERE lease_until IS NOT NULL;

CREATE VIEW ember_topic_visible AS
    SELECT h.*, t.revision, f.correction
    FROM ember_topic_heads AS h
    JOIN ember_topic_cards AS t ON t.id = h.topic_id
    LEFT JOIN ember_topic_feedback_matches AS f ON f.id = (
        SELECT max(m.id) FROM ember_topic_feedback_matches AS m WHERE m.claim_id = h.claim_id
    )
    WHERE (f.id IS NULL OR f.correction IS NOT NULL)
      AND NOT EXISTS (
        SELECT 1 FROM ember_topic_claims AS c
        JOIN ember_topic_feedback AS d USING (transcript_id, message_id, part)
        JOIN ember_topic_settings AS s ON s.owner_id = d.owner_id
        WHERE c.topic_id = h.topic_id AND d.correction IS NULL
          AND c.byte_start < d.byte_end AND d.byte_start < c.byte_end
      );
