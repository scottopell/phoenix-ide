use std::sync::LazyLock;

use phoenix_core::domain::reminder::ReminderTimestampUs;
use sqlx::SqliteConnection;

use crate::{Database, DbError, DbResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LivenessBlocker {
    NotIdle,
    ContinuationOpening,
    OwnedExecution,
    SteeringQueued,
    QuestionOpen,
    QuestionReply,
    LocalWatchInput,
    RemoteWatchInput,
    DueReminder,
    FutureReminder,
    WatchedExecution,
}

// CASE stops at the first matching fence or source. The caller has already pinned the
// receiving Global Ember product and head. The watch checks are global, not per workstream.
static COVERAGE_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT CASE
          WHEN target.state_kind <> 'idle' THEN 'not_idle'
          WHEN ({}) THEN 'continuation_opening'
          WHEN EXISTS (
              SELECT 1 FROM durable_turns t
              WHERE t.conversation_id = target.id AND t.owns_conversation = 1
          ) OR EXISTS (
              SELECT 1 FROM steering_execution_occurrences o
              WHERE o.conversation_id = target.id
                AND o.source_kind IN ('steering', 'seeded_fork', 'interaction_response')
          ) THEN 'owned_execution'
          WHEN EXISTS (
              SELECT 1 FROM steering_messages m WHERE m.conversation_id = target.id
          ) THEN 'steering_queued'
          WHEN EXISTS (
              SELECT 1 FROM coordinator_user_questions q
              WHERE q.coordinator_product_conversation_id = ?2 AND q.status = 'open'
          ) THEN 'question_open'
          WHEN EXISTS (
              SELECT 1 FROM coordinator_user_questions q
              WHERE q.coordinator_product_conversation_id = ?2
                AND q.status IN ('answered', 'dismissed') AND q.delivered_at_us IS NULL
          ) THEN 'question_reply'
          WHEN EXISTS (
              SELECT 1 FROM coordinator_watch_events e
              JOIN coordinator_watches w ON w.id = e.watch_id
              JOIN product_conversations p ON p.id = w.source_product_conversation_id
              WHERE e.delivery_state = 'pending' AND e.continuation_state = 'none'
                AND NOT EXISTS (SELECT 1 FROM coordinator_event_feature_retirements retired
                                WHERE retired.event_id = e.event_id)
                AND e.route_kind = 'subscription' AND w.ended_at_us IS NULL
                AND p.ordinary_lifecycle = 'open'
          ) THEN 'local_watch_input'
          WHEN ?4 AND EXISTS (
              SELECT 1 FROM federation_remote_admissions a
              JOIN federation_remote_subscriptions s USING (destination_instance_id, subscription_id)
              WHERE a.accepted_transcript_id IS NULL AND a.suppression_reason IS NULL
                AND NOT EXISTS (
                    SELECT 1 FROM federation_pending_unsubscribes u
                    WHERE u.destination_instance_id = a.destination_instance_id
                      AND u.subscription_id = a.subscription_id
                )
                AND NOT EXISTS (
                    SELECT 1 FROM federation_remote_admissions prefix
                    WHERE prefix.destination_instance_id = a.destination_instance_id
                      AND prefix.subscription_id = a.subscription_id
                      AND prefix.kind = 'fact'
                      AND prefix.accepted_transcript_id IS NULL AND prefix.suppression_reason IS NULL
                      AND (a.kind = 'gap' OR (prefix.after_cursor, prefix.through_cursor)
                                             < (a.after_cursor, a.through_cursor))
                )
                AND (
                    (a.kind = 'fact' AND a.through_cursor > s.admitted_cursor
                     AND a.authorization_id IS NOT NULL
                     AND EXISTS (SELECT 1 FROM federation_received_facts f WHERE f.admission_id = a.admission_id)
                     AND (s.state = 'failed_gap' OR (s.state = 'active' AND s.enrolled = 1 AND EXISTS (
                         SELECT 1 FROM federation_peer_connections peer
                         WHERE peer.peer_instance_id = s.destination_instance_id
                     ))))
                    OR (a.kind = 'gap' AND s.state = 'failed_gap'
                        AND EXISTS (SELECT 1 FROM federation_received_gaps g WHERE g.admission_id = a.admission_id))
                )
          ) THEN 'remote_watch_input'
          WHEN EXISTS (
              SELECT 1 FROM reminders r
              WHERE r.product_conversation_id = ?2
                AND (r.state = 'scheduled' AND r.due_at_us <= ?3 OR r.state = 'due'
                     AND NOT EXISTS (
                         SELECT 1 FROM conversations owner
                         JOIN durable_turns t ON t.conversation_id = owner.id
                         WHERE owner.product_conversation_id = r.product_conversation_id
                           AND t.client_turn_key = 'reminder:' || r.id || ':' || r.revision
                           AND t.origin_kind = 'scheduled_reminder' AND t.origin_reminder_id = r.id
                     ) AND NOT EXISTS (
                         SELECT 1 FROM conversations owner
                         JOIN steering_acceptance_receipts receipt ON receipt.conversation_id = owner.id
                         WHERE owner.product_conversation_id = r.product_conversation_id
                           AND receipt.message_id = 'reminder:' || r.id || ':' || r.revision
                           AND receipt.origin_reminder_id = r.id AND receipt.request_fingerprint IS NOT NULL
                     ))
          ) THEN 'due_reminder'
          WHEN EXISTS (
              SELECT 1 FROM reminders r WHERE r.product_conversation_id = ?2
                AND r.state = 'scheduled' AND r.due_at_us > ?3
          ) THEN 'future_reminder'
          WHEN EXISTS (
              SELECT 1 FROM coordinator_watches w
              JOIN product_conversations p ON p.id = w.source_product_conversation_id
              JOIN conversations c ON c.product_conversation_id = p.id
              WHERE w.ended_at_us IS NULL AND p.kind = 'ordinary' AND p.ordinary_lifecycle = 'open'
                AND c.runtime_role = 'user' AND c.archived = 0
                AND c.parent_conversation_id IS NULL AND c.continued_in_conv_id IS NULL
                AND NOT EXISTS (SELECT 1 FROM execution_cancel_observations stop WHERE stop.conversation_id = c.id)
                AND NOT EXISTS (
                    SELECT 1 FROM durable_turns t JOIN direct_turn_terminal_obligations stop
                        ON stop.turn_id = t.turn_id AND stop.expected_generation = t.generation
                    WHERE t.conversation_id = c.id AND t.owns_conversation = 1
                )
                AND (
                    EXISTS (
                        SELECT 1 FROM durable_turns t
                        WHERE t.conversation_id = c.id AND t.owns_conversation = 1
                          AND (c.state_kind IN ('llm_requesting', 'seeded_llm_requesting',
                                'server_overload_retrying', 'tool_executing', 'awaiting_sub_agents', 'awaiting_continuation')
                               OR (c.state_kind = 'idle' AND t.materialized = 0))
                    ) OR EXISTS (
                        SELECT 1 FROM steering_execution_occurrences o
                        WHERE o.conversation_id = c.id
                          AND c.state_kind IN ('llm_requesting', 'seeded_llm_requesting',
                               'server_overload_retrying', 'tool_executing', 'awaiting_sub_agents', 'awaiting_continuation')
                          AND o.source_kind IN ('steering', 'seeded_fork', 'interaction_response')
                    )
                )
          ) THEN 'watched_execution'
          END FROM conversations target WHERE target.id = ?1 AND target.product_conversation_id = ?2",
        Database::PENDING_CONTINUATION_OPENING_SQL,
    )
});

pub(super) async fn coverage(
    conn: &mut SqliteConnection,
    product_id: &str,
    transcript_id: &str,
    now: ReminderTimestampUs,
    remote_enabled: bool,
) -> DbResult<Option<super::LivenessBlocker>> {
    let blocker: Option<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(COVERAGE_SQL.as_str()))
        .bind(transcript_id)
        .bind(product_id)
        .bind(now.get())
        .bind(remote_enabled)
        .fetch_one(conn)
        .await?;
    let blocker = match blocker.as_deref() {
        None => None,
        Some("not_idle") => Some(LivenessBlocker::NotIdle),
        Some("continuation_opening") => Some(LivenessBlocker::ContinuationOpening),
        Some("owned_execution") => Some(LivenessBlocker::OwnedExecution),
        Some("steering_queued") => Some(LivenessBlocker::SteeringQueued),
        Some("question_open") => Some(LivenessBlocker::QuestionOpen),
        Some("question_reply") => Some(LivenessBlocker::QuestionReply),
        Some("local_watch_input") => Some(LivenessBlocker::LocalWatchInput),
        Some("remote_watch_input") => Some(LivenessBlocker::RemoteWatchInput),
        Some("due_reminder") => Some(LivenessBlocker::DueReminder),
        Some("future_reminder") => Some(LivenessBlocker::FutureReminder),
        Some("watched_execution") => Some(LivenessBlocker::WatchedExecution),
        Some(other) => {
            return Err(DbError::Serialization(format!(
                "unknown Ember liveness blocker {other}"
            )))
        }
    };
    Ok(blocker)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Conversation, CreateReminderInput};
    use phoenix_core::domain::{
        db_schema::InputOrigin,
        instance_identity::InstanceId,
        reminder::{ReminderText, ReminderTimezone},
        sm_event::SteerEntry,
    };

    async fn ember_fixture() -> (Database, Conversation) {
        let db = Database::open_in_memory().await.unwrap();
        let ember = db
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .unwrap();
        (db, ember)
    }

    fn time(us: i64) -> ReminderTimestampUs {
        ReminderTimestampUs::parse(us).unwrap()
    }

    async fn blocker(db: &Database, ember: &Conversation, now: i64) -> Option<LivenessBlocker> {
        let mut tx = db.pool().begin().await.unwrap();
        coverage(
            &mut tx,
            ember.product_conversation_id.as_str(),
            &ember.id,
            time(now),
            true,
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn due_reminder_blocks_before_promotion_but_not_after_accepted_steering_drains() {
        let (db, ember) = ember_fixture().await;
        assert_eq!(blocker(&db, &ember, 10).await, None);
        let mut input = CreateReminderInput {
            source_transcript_id: ember.id.clone(),
            source_message_id: "liveness-message".into(),
            source_tool_use_id: "cancelled-call".into(),
            request_fingerprint: "a".repeat(64),
            text: ReminderText::parse("Check back").unwrap(),
            due_at_us: time(20),
            timezone: ReminderTimezone::parse("America/New_York").unwrap(),
            now_us: time(10),
        };
        let cancelled = db.create_reminder(&input).await.unwrap();
        assert_eq!(
            blocker(&db, &ember, 19).await,
            Some(LivenessBlocker::FutureReminder)
        );
        db.cancel_reminder(&ember.id, &cancelled.id, cancelled.revision, time(19))
            .await
            .unwrap();
        assert_eq!(blocker(&db, &ember, 19).await, None);

        input.source_tool_use_id = "due-call".into();
        let due = db.create_reminder(&input).await.unwrap();
        assert_eq!(
            blocker(&db, &ember, 20).await,
            Some(LivenessBlocker::DueReminder)
        );
        db.promote_due_reminders(time(20), 100).await.unwrap();
        assert_eq!(
            blocker(&db, &ember, 20).await,
            Some(LivenessBlocker::DueReminder)
        );
        db.append_steering_entry(
            &ember.id,
            &SteerEntry {
                message_id: due.input_message_id(),
                origin: InputOrigin::ScheduledReminder {
                    reminder_id: due.id,
                },
                text: due.text.as_str().into(),
                llm_text: None,
                images: vec![],
                files: vec![],
                user_agent: None,
                skill_invocation: None,
            },
            "coverage-reminder-fingerprint",
        )
        .await
        .unwrap();
        assert_eq!(
            blocker(&db, &ember, 20).await,
            Some(LivenessBlocker::SteeringQueued)
        );
        sqlx::query("DELETE FROM steering_messages WHERE conversation_id = ?1")
            .bind(&ember.id)
            .execute(db.pool())
            .await
            .unwrap();
        assert_eq!(blocker(&db, &ember, 20).await, None);
    }

    #[tokio::test]
    async fn only_runnable_owned_watched_execution_or_an_eligible_fact_counts() {
        let (db, ember) = ember_fixture().await;
        let worker = db
            .create_conversation(
                "coverage-worker",
                "coverage-worker",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .unwrap();
        db.watch_product_conversation(&worker.product_conversation_id)
            .await
            .unwrap();
        let project = |state| {
            sqlx::query("UPDATE conversations SET state_kind = ?1, state = json_object('type', ?1) WHERE id = ?2")
                .bind(state)
                .bind(&worker.id)
                .execute(db.pool())
        };
        assert_eq!(blocker(&db, &ember, 20).await, None, "enrollment alone");
        project("llm_requesting").await.unwrap();
        assert_eq!(
            blocker(&db, &ember, 20).await,
            None,
            "projection without owner"
        );
        sqlx::query("INSERT INTO messages (message_id, conversation_id, sequence_id, message_type, content, created_at)
                     VALUES ('coverage-worker-input', ?1, 1, 'user', '[]', '2026-06-01T00:00:00Z')")
            .bind(&worker.id).execute(db.pool()).await.unwrap();
        sqlx::query(
            "INSERT INTO steering_execution_occurrences (conversation_id, message_id)
                     VALUES (?1, 'coverage-worker-input')",
        )
        .bind(&worker.id)
        .execute(db.pool())
        .await
        .unwrap();
        assert_eq!(
            blocker(&db, &ember, 20).await,
            Some(LivenessBlocker::WatchedExecution)
        );
        project("awaiting_continuation").await.unwrap();
        assert_eq!(
            blocker(&db, &ember, 20).await,
            Some(LivenessBlocker::WatchedExecution)
        );
        sqlx::query("INSERT INTO execution_cancel_observations(conversation_id) VALUES (?1)")
            .bind(&worker.id)
            .execute(db.pool())
            .await
            .unwrap();
        assert_eq!(
            blocker(&db, &ember, 20).await,
            None,
            "Stop committed before phase checkpoint"
        );
        sqlx::query("DELETE FROM execution_cancel_observations WHERE conversation_id = ?1")
            .bind(&worker.id)
            .execute(db.pool())
            .await
            .unwrap();
        for state in [
            "idle",
            "awaiting_task_approval",
            "awaiting_user_response",
            "awaiting_recovery",
            "cancelling_tool",
        ] {
            project(state).await.unwrap();
            assert_eq!(blocker(&db, &ember, 20).await, None, "{state}");
        }
        sqlx::query("INSERT INTO coordinator_watch_events
                     (event_id, route_kind, watch_id, source_occurrence_kind, source_occurrence_id,
                      source_generation, source_transcript_id, terminal_kind, occurred_at_us, continuation_state)
                     SELECT 'coverage-event', 'subscription', id, 'steering', 'coverage-worker-input',
                            0, ?1, 'completed', 18, 'awaiting'
                     FROM coordinator_watches WHERE source_product_conversation_id = ?2")
            .bind(&worker.id).bind(worker.product_conversation_id.as_str())
            .execute(db.pool()).await.unwrap();
        assert_eq!(
            blocker(&db, &ember, 20).await,
            None,
            "event waits for continuation"
        );
        sqlx::query("UPDATE coordinator_watch_events SET continuation_state = 'none' WHERE event_id = 'coverage-event'")
            .execute(db.pool()).await.unwrap();
        assert_eq!(
            blocker(&db, &ember, 20).await,
            Some(LivenessBlocker::LocalWatchInput)
        );
        db.unwatch_product_conversation(&worker.product_conversation_id)
            .await
            .unwrap();
        assert_eq!(blocker(&db, &ember, 20).await, None);
    }

    #[tokio::test]
    async fn open_and_answered_questions_block_until_delivery() {
        let (db, ember) = ember_fixture().await;
        db.post_coordinator_question("coverage-question", &ember.id, &[], 10)
            .await
            .unwrap();
        assert_eq!(
            blocker(&db, &ember, 20).await,
            Some(LivenessBlocker::QuestionOpen)
        );
        sqlx::query("UPDATE coordinator_user_questions SET status = 'answered', reply = 'Yes', settled_at_us = 19
                     WHERE request_id = 'coverage-question'")
            .execute(db.pool()).await.unwrap();
        assert_eq!(
            blocker(&db, &ember, 20).await,
            Some(LivenessBlocker::QuestionReply)
        );
        sqlx::query("UPDATE coordinator_user_questions SET delivered_at_us = 20 WHERE request_id = 'coverage-question'")
            .execute(db.pool()).await.unwrap();
        assert_eq!(blocker(&db, &ember, 20).await, None);
    }

    #[tokio::test]
    async fn remote_enrollment_and_suppressed_facts_do_not_count() {
        let (db, ember) = ember_fixture().await;
        let peer = InstanceId::new().to_string();
        sqlx::query("INSERT INTO federation_peer_connections
                     (peer_instance_id, peer_display_name, domain_or_ipv4_host, port, bearer_credential, created_at_us)
                     VALUES (?1, 'sender', 'peer.example', 443, ?2, 1)")
            .bind(&peer).bind(format!("phx_peer_{}", "a".repeat(43)))
            .execute(db.pool()).await.unwrap();
        sqlx::query(
            "INSERT INTO federation_remote_subscriptions
                     (destination_instance_id, subscription_id, product_id, enrolled)
                     VALUES (?1, 'coverage-subscription', 'coverage-remote-worker', 1)",
        )
        .bind(&peer)
        .execute(db.pool())
        .await
        .unwrap();
        assert_eq!(blocker(&db, &ember, 20).await, None);
        sqlx::query("INSERT INTO federation_remote_admissions
                     (admission_id, destination_instance_id, subscription_id, kind, after_cursor, through_cursor)
                     VALUES ('federation:coverage-fact', ?1, 'coverage-subscription', 'fact', 0, 1)")
            .bind(&peer).execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO federation_received_facts
                     (admission_id, destination_instance_id, event_id, occurrence_kind, occurrence_id,
                      occurrence_generation, source_transcript_id, outcome, occurred_at_us)
                     VALUES ('federation:coverage-fact', ?1, ?2, 'steering', 'remote-execution', 0,
                             'remote-transcript', 'completed', 19)")
            .bind(&peer).bind(uuid::Uuid::new_v4().to_string()).execute(db.pool()).await.unwrap();
        assert_eq!(
            blocker(&db, &ember, 20).await,
            None,
            "staged is not yet authorized"
        );
        sqlx::query("INSERT INTO federation_remote_navigation (admission_id, stable_path, source_path)
                     VALUES ('federation:coverage-fact', '/c/coverage-remote-worker', '/c/coverage-remote-worker?source_transcript=remote-transcript')")
            .execute(db.pool()).await.unwrap();
        sqlx::query("UPDATE federation_remote_admissions SET authorization_requested = 1, authorization_id = ?1
                    WHERE admission_id = 'federation:coverage-fact'")
            .bind(uuid::Uuid::new_v4().to_string()).execute(db.pool()).await.unwrap();
        assert_eq!(
            blocker(&db, &ember, 20).await,
            Some(LivenessBlocker::RemoteWatchInput)
        );
        sqlx::query("UPDATE federation_remote_subscriptions SET enrolled = 0 WHERE subscription_id = 'coverage-subscription'")
            .execute(db.pool()).await.unwrap();
        assert_eq!(blocker(&db, &ember, 20).await, None);
    }
}
