ALTER TABLE federation_subscriptions ADD COLUMN event_profile TEXT NOT NULL DEFAULT 'terminal_v1'
    CHECK(event_profile IN ('terminal_v1','terminal_and_waits_v2'));
CREATE TRIGGER federation_subscription_profile_immutable
BEFORE UPDATE OF event_profile ON federation_subscriptions
WHEN NEW.event_profile != OLD.event_profile
BEGIN SELECT RAISE(ABORT, 'subscription event profile is immutable'); END;

ALTER TABLE federation_remote_subscriptions ADD COLUMN event_profile TEXT NOT NULL DEFAULT 'terminal_v1'
    CHECK(event_profile IN ('terminal_v1','terminal_and_waits_v2'));
CREATE TRIGGER federation_remote_profile_immutable
BEFORE UPDATE OF event_profile ON federation_remote_subscriptions
WHEN OLD.enrolled = 1 AND NEW.event_profile != OLD.event_profile
BEGIN SELECT RAISE(ABORT, 'enrolled remote subscription event profile is immutable'); END;

CREATE TEMP TABLE _m203_terminal_identities AS SELECT * FROM federation_terminal_identities;
CREATE TEMP TABLE _m203_terminal_payloads AS SELECT * FROM federation_terminal_payloads;
CREATE TEMP TABLE _m203_delivery_authorizations AS SELECT * FROM federation_delivery_authorizations;
CREATE TEMP TABLE _m203_received_facts AS SELECT * FROM federation_received_facts;

DROP TABLE federation_delivery_authorizations;
DROP TABLE federation_terminal_payloads;
DROP TABLE federation_terminal_identities;
DROP TABLE federation_received_facts;

CREATE TABLE federation_terminal_identities (
    event_id TEXT PRIMARY KEY NOT NULL,
    subscription_id TEXT NOT NULL REFERENCES federation_subscriptions(id) ON DELETE CASCADE,
    occurrence_kind TEXT NOT NULL
        CHECK(occurrence_kind IN ('direct_turn','steering','seeded_fork','interaction_response','creation','continuation_summary','task_approval_wait','question_request')),
    occurrence_id TEXT NOT NULL,
    generation INTEGER NOT NULL CHECK(generation >= 0),
    sequence INTEGER CHECK(sequence > 0),
    continuation_state TEXT NOT NULL CHECK(continuation_state IN ('none','awaiting','suppressed')),
    evidence_release_reason TEXT
        CHECK(evidence_release_reason IS NULL OR evidence_release_reason IN ('settled','trust_revoked','source_closed','subscription_replaced','expired')),
    CHECK(occurrence_kind NOT IN ('task_approval_wait','question_request')
          OR (generation = 0 AND continuation_state = 'none')),
    UNIQUE(subscription_id, occurrence_kind, occurrence_id, generation),
    UNIQUE(subscription_id, sequence)
);
CREATE TABLE federation_terminal_payloads (
    event_id TEXT PRIMARY KEY NOT NULL
        REFERENCES federation_terminal_identities(event_id) ON DELETE CASCADE,
    source_transcript_id TEXT NOT NULL,
    outcome TEXT NOT NULL
        CHECK(outcome IN ('completed','failed','cancelled','awaiting_task_approval','awaiting_user_response')),
    context_exhausted INTEGER NOT NULL CHECK(context_exhausted IN (0,1)),
    occurred_at_us INTEGER NOT NULL CHECK(occurred_at_us >= 0),
    payload_bytes INTEGER NOT NULL CHECK(payload_bytes >= 0),
    CHECK(outcome IN ('completed','failed','cancelled') OR context_exhausted = 0)
);
CREATE TABLE federation_delivery_authorizations (
    authorization_id TEXT PRIMARY KEY NOT NULL,
    subscription_id TEXT NOT NULL REFERENCES federation_subscriptions(id) ON DELETE CASCADE,
    after_cursor INTEGER NOT NULL CHECK(after_cursor >= 0),
    through_cursor INTEGER NOT NULL CHECK(through_cursor > after_cursor),
    kind TEXT NOT NULL CHECK(kind IN ('fact','gap')),
    event_id TEXT REFERENCES federation_terminal_identities(event_id) ON DELETE CASCADE,
    gap_reason TEXT CHECK(gap_reason IN ('event_count','payload_bytes','disconnected_age')),
    gap_transcript_id TEXT,
    gap_outcome TEXT CHECK(gap_outcome IN ('completed','failed','cancelled')),
    gap_failed_at_us INTEGER CHECK(gap_failed_at_us IS NULL OR gap_failed_at_us >= 0),
    CHECK((kind = 'fact' AND event_id IS NOT NULL AND gap_reason IS NULL
                         AND gap_transcript_id IS NULL AND gap_outcome IS NULL
                         AND gap_failed_at_us IS NULL)
       OR (kind = 'gap' AND event_id IS NULL AND gap_reason IS NOT NULL
                        AND gap_transcript_id IS NOT NULL AND gap_failed_at_us IS NOT NULL)),
    UNIQUE(subscription_id, after_cursor, through_cursor, kind)
);
CREATE TABLE federation_received_facts (
    admission_id TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL DEFAULT 'fact' CHECK(kind = 'fact'),
    destination_instance_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    occurrence_kind TEXT NOT NULL
        CHECK(occurrence_kind IN ('direct_turn','steering','seeded_fork','interaction_response','creation','continuation_summary','task_approval_wait','question_request')),
    occurrence_id TEXT NOT NULL CHECK(length(occurrence_id) > 0),
    occurrence_generation INTEGER NOT NULL CHECK(occurrence_generation >= 0),
    source_transcript_id TEXT NOT NULL,
    outcome TEXT NOT NULL
        CHECK(outcome IN ('completed','failed','cancelled','awaiting_task_approval','awaiting_user_response')),
    occurred_at_us INTEGER NOT NULL CHECK(occurred_at_us >= 0),
    CHECK(CASE occurrence_kind
              WHEN 'task_approval_wait' THEN outcome = 'awaiting_task_approval' AND occurrence_generation = 0
              WHEN 'question_request' THEN outcome = 'awaiting_user_response' AND occurrence_generation = 0
              ELSE outcome IN ('completed','failed','cancelled')
          END),
    FOREIGN KEY(admission_id, kind)
        REFERENCES federation_remote_admissions(admission_id, kind),
    UNIQUE(destination_instance_id, event_id)
);

INSERT INTO federation_terminal_identities(event_id, subscription_id, occurrence_kind, occurrence_id,
    generation, sequence, continuation_state, evidence_release_reason)
SELECT event_id, subscription_id, occurrence_kind, occurrence_id,
    generation, sequence, continuation_state, evidence_release_reason
FROM _m203_terminal_identities;
INSERT INTO federation_terminal_payloads(event_id, source_transcript_id, outcome, context_exhausted,
    occurred_at_us, payload_bytes)
SELECT event_id, source_transcript_id, outcome, context_exhausted, occurred_at_us, payload_bytes
FROM _m203_terminal_payloads;
INSERT INTO federation_delivery_authorizations(authorization_id, subscription_id, after_cursor,
    through_cursor, kind, event_id, gap_reason, gap_transcript_id, gap_outcome, gap_failed_at_us)
SELECT authorization_id, subscription_id, after_cursor, through_cursor, kind, event_id,
    gap_reason, gap_transcript_id, gap_outcome, gap_failed_at_us
FROM _m203_delivery_authorizations;
INSERT INTO federation_received_facts(admission_id, kind, destination_instance_id, event_id,
    occurrence_kind, occurrence_id, occurrence_generation, source_transcript_id, outcome, occurred_at_us)
SELECT admission_id, kind, destination_instance_id, event_id,
    occurrence_kind, occurrence_id, occurrence_generation, source_transcript_id, outcome, occurred_at_us
FROM _m203_received_facts;

DROP TABLE _m203_terminal_identities;
DROP TABLE _m203_terminal_payloads;
DROP TABLE _m203_delivery_authorizations;
DROP TABLE _m203_received_facts;

CREATE TRIGGER federation_event_identity_immutable
BEFORE UPDATE OF subscription_id, occurrence_kind, occurrence_id, generation
ON federation_terminal_identities
BEGIN SELECT RAISE(ABORT, 'subscription event identity is immutable'); END;
CREATE TRIGGER federation_wait_event_requires_wait_profile
BEFORE INSERT ON federation_terminal_identities
WHEN NEW.occurrence_kind IN ('task_approval_wait','question_request')
 AND NOT EXISTS (
     SELECT 1 FROM federation_subscriptions s
     WHERE s.id = NEW.subscription_id AND s.event_profile = 'terminal_and_waits_v2'
 )
BEGIN SELECT RAISE(ABORT, 'wait events require the terminal_and_waits_v2 profile'); END;
CREATE TRIGGER federation_event_payload_outcome_pairing
BEFORE INSERT ON federation_terminal_payloads
WHEN NOT EXISTS (
    SELECT 1 FROM federation_terminal_identities i
    WHERE i.event_id = NEW.event_id
      AND CASE i.occurrence_kind
              WHEN 'task_approval_wait' THEN NEW.outcome = 'awaiting_task_approval'
              WHEN 'question_request' THEN NEW.outcome = 'awaiting_user_response'
              ELSE NEW.outcome IN ('completed','failed','cancelled')
          END
)
BEGIN SELECT RAISE(ABORT, 'event payload outcome does not match its occurrence kind'); END;
CREATE TRIGGER federation_event_payload_outcome_immutable
BEFORE UPDATE OF event_id, outcome ON federation_terminal_payloads
BEGIN SELECT RAISE(ABORT, 'event payload outcome is immutable'); END;
CREATE TRIGGER federation_received_wait_requires_wait_profile
BEFORE INSERT ON federation_received_facts
WHEN NEW.occurrence_kind IN ('task_approval_wait','question_request')
 AND NOT EXISTS (
     SELECT 1 FROM federation_remote_admissions a
     JOIN federation_remote_subscriptions s
       ON s.destination_instance_id = a.destination_instance_id
      AND s.subscription_id = a.subscription_id
     WHERE a.admission_id = NEW.admission_id
       AND s.enrolled = 1
       AND s.event_profile = 'terminal_and_waits_v2'
 )
BEGIN SELECT RAISE(ABORT, 'received wait events require the terminal_and_waits_v2 profile'); END;
