//! REQ-REM-004/005/007: clock facts submitted through ordinary input admission.
use std::{sync::Arc, time::Duration};

use phoenix_core::domain::{db_schema::InputOrigin, reminder::ReminderTimestampUs};
use phoenix_db::DueReminderCursor;

use crate::{
    runtime::RuntimeManager,
    send_chat_service::{
        MessageExpansionPolicy, SendChatApplicationService, SendChatOutcome, SendChatRequest,
    },
};

pub(crate) async fn deliver_pass(runtime: &Arc<RuntimeManager>, now: ReminderTimestampUs) {
    let db = runtime.db();
    let Ok(authority) = runtime.acquire_local_authority_pass() else {
        return;
    };
    let command = crate::reminder_service::ReminderWritePass::new(
        authority,
        "reminder_promotion_unclassified",
    );
    let result = match db.promote_due_reminders(now, 100).await {
        Ok(reminders) => {
            phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(Ok(reminders))
        }
        Err(error) => {
            tracing::error!(%error, "reminder clock promotion commit could not be classified");
            phoenix_db::workflow::LocalAuthorityResult::DurableFactUnclassified
        }
    };
    if command.complete(result).is_err() {
        return;
    }
    let service = SendChatApplicationService::new(db.clone(), runtime.clone());
    let mut cursor = None;
    loop {
        let rows = match db.pending_due_reminders(cursor.as_ref(), 16).await {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(%error,"due reminder discovery failed");
                return;
            }
        };
        if rows.is_empty() {
            break;
        }
        for row in rows {
            cursor = Some(DueReminderCursor {
                due_at_us: row.reminder.due_at_us,
                reminder_id: row.reminder.id.clone(),
            });
            let request = SendChatRequest {
                conversation_id: row.transcript_id,
                origin: InputOrigin::ScheduledReminder {
                    reminder_id: row.reminder.id.clone(),
                },
                text: row.reminder.text.as_str().to_owned(),
                message_id: row.reminder.input_message_id(),
                images: Vec::new(),
                files: Vec::new(),
                user_agent: None,
                expansion_policy: MessageExpansionPolicy::LiteralText,
            };
            match service.send(request).await {
                Ok(
                    SendChatOutcome::Delivered
                    | SendChatOutcome::AlreadyPersisted
                    | SendChatOutcome::QueuedAsSteering,
                ) => {}
                Ok(SendChatOutcome::Rejected { message, code }) => {
                    tracing::debug!(reminder_id=%row.reminder.id.as_str(),code,%message,"reminder admission refused; retrying through ordinary admission");
                }
                Err(error) => {
                    tracing::warn!(reminder_id=%row.reminder.id.as_str(),%error,"reminder admission failed; retrying");
                }
            }
        }
    }
}

pub(crate) async fn next_wait(
    runtime: &RuntimeManager,
    now: ReminderTimestampUs,
    maximum: Duration,
) -> Duration {
    match runtime.db().next_reminder_deadline().await {
        Ok(Some(deadline)) if deadline <= now => {
            maximum.min(crate::runtime::direct_turn_worker::ERROR_RETRY_INTERVAL)
        }
        Ok(Some(deadline)) => maximum.min(Duration::from_micros(
            u64::try_from(deadline.get() - now.get()).unwrap_or_default(),
        )),
        Ok(None) => maximum,
        Err(error) => {
            tracing::warn!(%error,"reminder deadline discovery failed");
            maximum
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use phoenix_core::domain::{
        reminder::{Reminder, ReminderState, ReminderText, ReminderTimezone},
        sm_state::ConvState,
    };
    use phoenix_db::{CreateReminderInput, Database};

    #[tokio::test]
    async fn ordinary_direct_input_cannot_claim_reminder_occurrence_identity() {
        ordinary_input_cannot_claim_reminder_identity(false).await;
    }

    #[tokio::test]
    async fn ordinary_steering_input_cannot_claim_reminder_occurrence_identity() {
        ordinary_input_cannot_claim_reminder_identity(true).await;
    }

    #[tokio::test]
    async fn canonical_reminder_alias_cannot_block_due_materialization() {
        canonical_alias_cannot_block_materialization(false).await;
    }

    #[tokio::test]
    async fn cross_conversation_canonical_reminder_alias_cannot_block_due_materialization() {
        canonical_alias_cannot_block_materialization(true).await;
    }

    async fn canonical_alias_cannot_block_materialization(cross_conversation: bool) {
        use phoenix_core::domain::db_schema::{Message, MessageContent, MessageType};
        let db = Database::open_in_memory().await.unwrap();
        let source = db
            .create_conversation("canonical-target", "target", "/tmp", true, None, None)
            .await
            .unwrap();
        let reminder = save(&db, &source.id, "create").await;
        let attacker = if cross_conversation {
            db.create_conversation("canonical-attacker", "attacker", "/tmp", true, None, None)
                .await
                .unwrap()
                .id
        } else {
            source.id.clone()
        };
        let runtime = manager(&db);
        let busy = ConvState::LlmRequesting { attempt: 1 };
        db.update_conversation_state(&attacker, &busy)
            .await
            .unwrap();
        runtime.inject_handle_for_test(&attacker, busy).await;
        let alias = format!("{}:{}", source.id, reminder.input_message_id());
        let outcome = SendChatApplicationService::new(db.clone(), runtime)
            .send(SendChatRequest {
                conversation_id: attacker.clone(),
                origin: InputOrigin::UserApi,
                text: "unrelated ordinary input".into(),
                message_id: alias.clone(),
                images: vec![],
                files: vec![],
                user_agent: None,
                expansion_policy: MessageExpansionPolicy::LiteralText,
            })
            .await
            .unwrap();
        if outcome == SendChatOutcome::QueuedAsSteering {
            let queue = db.get_steering_queue(&attacker).await.unwrap();
            let message = Message {
                message_id: queue[0].message_id.clone(),
                origin: queue[0].origin.clone(),
                conversation_id: attacker.clone(),
                sequence_id: 1,
                message_type: MessageType::User,
                content: MessageContent::user(&queue[0].text),
                display_data: None,
                usage_data: None,
                created_at: phoenix_time::utc_now(),
            };
            db.commit_steering_drain(
                &attacker,
                &[message],
                &ConvState::LlmRequesting { attempt: 1 },
                phoenix_time::utc_now(),
            )
            .await
            .unwrap();
            db.add_message(
                "ordinary-response",
                &attacker,
                &MessageContent::Agent(vec![]),
                None,
                None,
            )
            .await
            .unwrap();
            db.update_conversation_state(&attacker, &ConvState::Idle)
                .await
                .unwrap();
        } else {
            assert!(
                matches!(
                    outcome,
                    SendChatOutcome::Rejected {
                        code: "reserved_message_id",
                        ..
                    }
                ),
                "{outcome:?}"
            );
            db.update_conversation_state(&attacker, &ConvState::Idle)
                .await
                .unwrap();
        }
        deliver_pass(&manager(&db), time(30)).await;
        assert_materialized_reminder(&db, &source.id, &alias, &reminder).await;
    }

    async fn assert_materialized_reminder(
        db: &Database,
        transcript: &str,
        alias: &str,
        reminder: &Reminder,
    ) {
        use phoenix_core::domain::{
            db_schema::MessageContent, sm_event::PreparedDirectTurnPayload,
        };
        use phoenix_db::workflow::{
            ClaimAuthoritativeTurnInput, LocalAuthorityResult, MaterializeAuthoritativeTurnInput,
            MaterializeAuthoritativeTurnOutcome,
        };
        use phoenix_workflow::{ConversationAuthority, LeaseExpiry, ProcessIncarnation, Timestamp};
        let repository = db.workflow_repository();
        let turn = repository
            .load_owning_authoritative_turn(&ConversationAuthority(transcript.into()))
            .await
            .unwrap()
            .unwrap();
        let workflow_id = repository
            .workflow_id_for_turn(turn.id)
            .await
            .unwrap()
            .unwrap();
        let now = Timestamp(phoenix_time::utc_now().timestamp().try_into().unwrap());
        let claim = repository
            .claim_authoritative_turn(&ClaimAuthoritativeTurnInput {
                turn_id: turn.id,
                workflow_id,
                process_incarnation: ProcessIncarnation(1),
                now,
                lease_until: LeaseExpiry(now.0 + 60),
            })
            .await
            .unwrap();
        let result = repository
            .materialize_authoritative_turn(&MaterializeAuthoritativeTurnInput {
                turn_id: turn.id,
                authority: claim.authority.unwrap(),
                prepared: PreparedDirectTurnPayload::from_exact_bytes(turn.prepared.payload())
                    .unwrap(),
                sequence_id: 3,
                created_at: now,
                accepted_state: ConvState::LlmRequesting { attempt: 1 },
                state_updated_at: phoenix_time::utc_now(),
                now,
            })
            .await;
        assert!(
            matches!(
                result,
                LocalAuthorityResult::DurableFactEstablished(
                    MaterializeAuthoritativeTurnOutcome::Materialized(_)
                        | MaterializeAuthoritativeTurnOutcome::ExactReplay(_)
                        | MaterializeAuthoritativeTurnOutcome::ClassifiedCommitted(_)
                )
            ),
            "canonical alias occupied reminder materialization: {result:?}"
        );
        let message = db.get_message_by_id(alias).await.unwrap();
        assert_eq!(
            message.origin,
            InputOrigin::ScheduledReminder {
                reminder_id: reminder.id.clone()
            }
        );
        assert_eq!(
            message.content,
            MessageContent::user(reminder.text.as_str())
        );
    }

    async fn ordinary_input_cannot_claim_reminder_identity(busy: bool) {
        let db = Database::open_in_memory().await.unwrap();
        let source = db
            .create_conversation("reminder-identity", "identity", "/tmp", true, None, None)
            .await
            .unwrap();
        let reminder = save(&db, &source.id, "create").await;
        let runtime = manager(&db);
        if busy {
            let state = ConvState::LlmRequesting { attempt: 1 };
            db.update_conversation_state(&source.id, &state)
                .await
                .unwrap();
            runtime.inject_handle_for_test(&source.id, state).await;
        }
        let service = SendChatApplicationService::new(db.clone(), runtime.clone());
        let outcome = service
            .send(SendChatRequest {
                conversation_id: source.id.clone(),
                origin: InputOrigin::UserApi,
                text: "unrelated ordinary input".into(),
                message_id: reminder.input_message_id(),
                images: vec![],
                files: vec![],
                user_agent: None,
                expansion_policy: MessageExpansionPolicy::LiteralText,
            })
            .await
            .unwrap();
        // Exercise removed-queue poisoning too before asserting the reservation.
        if busy {
            db.remove_steering_entries(&source.id, &[reminder.input_message_id()])
                .await
                .unwrap();
        }
        db.promote_due_reminders(time(30), 100).await.unwrap();
        let pending = db.pending_due_reminders(None, 100).await.unwrap();
        assert_eq!(
            pending.len(),
            1,
            "ordinary acceptance must not suppress the due occurrence: {outcome:?}"
        );
        assert!(
            matches!(
                outcome,
                SendChatOutcome::Rejected {
                    code: "reserved_message_id",
                    ..
                }
            ),
            "{outcome:?}"
        );
        deliver_pass(&runtime, time(30)).await;
        deliver_pass(&runtime, time(40)).await;
        if busy {
            let queue = db.get_steering_queue(&source.id).await.unwrap();
            assert_eq!(queue.len(), 1);
            assert_eq!(queue[0].text, reminder.text.as_str());
            assert_eq!(
                queue[0].origin,
                InputOrigin::ScheduledReminder {
                    reminder_id: reminder.id.clone()
                }
            );
            db.remove_steering_entries(&source.id, &[reminder.input_message_id()])
                .await
                .unwrap();
            deliver_pass(&runtime, time(50)).await;
            assert!(db.get_steering_queue(&source.id).await.unwrap().is_empty());
        } else {
            assert_eq!(count(&db, &reminder).await, 1);
            let origin: (String, String) = sqlx::query_as("SELECT origin_kind, origin_reminder_id FROM durable_turns WHERE client_turn_key=?1")
                .bind(reminder.input_message_id()).fetch_one(db.pool()).await.unwrap();
            assert_eq!(
                origin,
                ("scheduled_reminder".into(), reminder.id.as_str().into())
            );
        }
        assert!(db
            .pending_due_reminders(None, 100)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn scheduled_receipt_survives_queue_copy_continuation_removal_and_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("reminder-receipt.db");
        let path = path.to_str().unwrap();
        let db = Database::open_migrated_for_test(path).await.unwrap();
        let source = db
            .create_conversation("receipt-source", "source", "/tmp", true, None, None)
            .await
            .unwrap();
        let reminder = save(&db, &source.id, "create").await;
        let runtime = manager(&db);
        let busy = ConvState::LlmRequesting { attempt: 1 };
        db.update_conversation_state(&source.id, &busy)
            .await
            .unwrap();
        runtime.inject_handle_for_test(&source.id, busy).await;
        deliver_pass(&runtime, time(30)).await;
        let queue = db.get_steering_queue(&source.id).await.unwrap();
        assert_eq!(queue.len(), 1);
        let original_fingerprint = db
            .get_steering_acceptance_fingerprint(&source.id, &reminder.input_message_id())
            .await
            .unwrap()
            .unwrap();
        db.update_steering_queue(&source.id, &queue).await.unwrap();
        db.update_conversation_state(
            &source.id,
            &ConvState::ContextExhausted {
                summary: "Continue".into(),
            },
        )
        .await
        .unwrap();
        let successor = match db.continue_conversation(&source.id).await.unwrap() {
            phoenix_db::ContinueOutcome::Created(next) => next,
            other @ (phoenix_db::ContinueOutcome::AlreadyContinued(_)
            | phoenix_db::ContinueOutcome::ParentNotContextExhausted { .. }) => panic!("{other:?}"),
        };
        let receipt: (String, String) = sqlx::query_as("SELECT origin_reminder_id, request_fingerprint FROM steering_acceptance_receipts WHERE conversation_id=?1 AND message_id=?2")
            .bind(&successor.id).bind(reminder.input_message_id()).fetch_one(db.pool()).await.unwrap();
        assert_eq!(receipt.0, reminder.id.as_str());
        assert_eq!(receipt.1.len(), 64);
        assert_eq!(
            original_fingerprint,
            phoenix_db::SteeringAcceptanceFingerprint::Exact(receipt.1)
        );
        db.remove_steering_entries(&successor.id, &[reminder.input_message_id()])
            .await
            .unwrap();
        db.delete_conversation(&source.id).await.unwrap();
        drop(runtime);
        db.pool().close().await;
        let reopened = Database::open(path).await.unwrap();
        phoenix_db::run_pending_migrations(reopened.pool())
            .await
            .unwrap();
        assert!(reopened
            .pending_due_reminders(None, 100)
            .await
            .unwrap()
            .is_empty());
        deliver_pass(&manager(&reopened), time(50)).await;
        assert!(reopened
            .get_steering_queue(&successor.id)
            .await
            .unwrap()
            .is_empty());
        let (rows, awaiting_admission) =
            reopened.reminder_overview(&successor.id, 50).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, reminder.id);
        assert_eq!(awaiting_admission, 0);
        assert_eq!(count(&reopened, &reminder).await, 0);
    }

    #[tokio::test]
    async fn reminder_promotion_cannot_mutate_after_local_authority_closes() {
        let db = Database::open_in_memory().await.unwrap();
        let source = db
            .create_conversation("fenced-reminder", "fenced", "/tmp", true, None, None)
            .await
            .unwrap();
        let reminder = save(&db, &source.id, "create").await;
        let runtime = manager(&db);
        runtime
            .acquire_local_authority_pass()
            .unwrap()
            .close("test_closed");
        deliver_pass(&runtime, time(30)).await;
        assert_eq!(
            db.get_reminder(&source.id, &reminder.id)
                .await
                .unwrap()
                .unwrap()
                .state,
            ReminderState::Scheduled
        );
        assert_eq!(count(&db, &reminder).await, 0);
    }

    #[tokio::test]
    async fn reminder_promotion_without_a_classified_result_closes_authority() {
        let db = Database::open_in_memory().await.unwrap();
        let runtime = manager(&db);
        db.pool().close().await;
        deliver_pass(&runtime, time(30)).await;
        assert!(runtime.acquire_local_authority_pass().is_err());
    }

    fn time(value: i64) -> ReminderTimestampUs {
        ReminderTimestampUs::parse(value).unwrap()
    }
    fn manager(db: &Database) -> Arc<RuntimeManager> {
        Arc::new(RuntimeManager::new(
            db.clone(),
            Arc::new(phoenix_llm::ModelRegistry::new_empty()),
            crate::platform::PlatformCapability::None {
                details: "test".into(),
            },
            Arc::new(crate::tools::mcp::McpClientManager::new()),
            None,
        ))
    }
    async fn save(db: &Database, transcript: &str, call: &str) -> Reminder {
        db.create_reminder(&CreateReminderInput {
            source_transcript_id: transcript.into(),
            source_message_id: "assistant-message".into(),
            source_tool_use_id: call.into(),
            request_fingerprint: "a".repeat(64),
            text: ReminderText::parse("Check Safari and capture storage screenshots.").unwrap(),
            due_at_us: time(20),
            timezone: ReminderTimezone::parse("America/New_York").unwrap(),
            now_us: time(10),
        })
        .await
        .unwrap()
    }
    async fn count(db: &Database, reminder: &Reminder) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM durable_turns WHERE client_turn_key=?1")
            .bind(reminder.input_message_id())
            .fetch_one(db.pool())
            .await
            .unwrap()
    }
    #[tokio::test]
    async fn due_fact_survives_model_failure_and_restart_with_one_standard_admission() {
        let db = Database::open_in_memory().await.unwrap();
        let source = db
            .create_conversation("reminder-direct", "direct", "/tmp", true, None, None)
            .await
            .unwrap();
        let reminder = save(&db, &source.id, "create").await;
        // Crash after the durable clock fact and before ordinary admission.
        db.promote_due_reminders(time(21), 100).await.unwrap();
        let runtime = manager(&db);
        deliver_pass(&runtime, time(30)).await;
        assert_eq!(count(&db, &reminder).await, 1);
        assert!(db
            .pending_due_reminders(None, 100)
            .await
            .unwrap()
            .is_empty());
        let due = db
            .get_reminder(&source.id, &reminder.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            due.state,
            ReminderState::Due {
                occurred_at_us: time(21)
            }
        );
        let loaded: String = sqlx::query_scalar(
            "SELECT origin_reminder_id FROM durable_turns WHERE client_turn_key=?1",
        )
        .bind(reminder.input_message_id())
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(loaded, reminder.id.as_str());
        let repo = db.workflow_repository();
        let accepted = repo
            .load_owning_authoritative_turn(&phoenix_workflow::ConversationAuthority(
                source.id.clone(),
            ))
            .await
            .unwrap()
            .unwrap();
        repo.terminate_authoritative_turn(phoenix_workflow::TurnCommand::Cancel {
            turn_id: accepted.id,
            expected_generation: accepted.generation,
        })
        .await
        .unwrap();
        let stopped = repo
            .load_authoritative_turn(accepted.id)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            stopped.lifecycle,
            phoenix_workflow::TurnLifecycle::Terminal {
                terminal: phoenix_workflow::TurnTerminal::Cancelled,
                ..
            }
        ));
        let restarted = manager(&db);
        deliver_pass(&restarted, time(100)).await;
        assert_eq!(count(&db, &reminder).await, 1);
    }
    #[tokio::test]
    async fn busy_uses_standard_steering_and_removed_input_is_not_recreated() {
        let db = Database::open_in_memory().await.unwrap();
        let source = db
            .create_conversation("reminder-steering", "queue", "/tmp", true, None, None)
            .await
            .unwrap();
        let reminder = save(&db, &source.id, "create").await;
        db.update_conversation_state(&source.id, &ConvState::LlmRequesting { attempt: 1 })
            .await
            .unwrap();
        let runtime = manager(&db);
        runtime
            .inject_handle_for_test(&source.id, ConvState::LlmRequesting { attempt: 1 })
            .await;
        deliver_pass(&runtime, time(30)).await;
        let queue = db.get_steering_queue(&source.id).await.unwrap();
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].message_id, reminder.input_message_id());
        assert_eq!(
            queue[0].origin,
            InputOrigin::ScheduledReminder {
                reminder_id: reminder.id.clone()
            }
        );
        db.remove_steering_entries(&source.id, &[reminder.input_message_id()])
            .await
            .unwrap();
        assert!(db.get_steering_queue(&source.id).await.unwrap().is_empty());
        deliver_pass(&manager(&db), time(100)).await;
        assert!(db.get_steering_queue(&source.id).await.unwrap().is_empty());
        assert!(db
            .pending_due_reminders(None, 100)
            .await
            .unwrap()
            .is_empty());
    }
    #[tokio::test]
    async fn reminder_routes_to_stable_conversation_successor() {
        for busy in [false, true] {
            let db = Database::open_in_memory().await.unwrap();
            let source = db
                .create_conversation("reminder-old", "old", "/tmp", true, None, None)
                .await
                .unwrap();
            let reminder = save(&db, &source.id, "create").await;
            db.update_conversation_state(
                &source.id,
                &ConvState::ContextExhausted {
                    summary: "Continue".into(),
                },
            )
            .await
            .unwrap();
            let next = match db.continue_conversation(&source.id).await.unwrap() {
                phoenix_db::ContinueOutcome::Created(next) => next,
                other @ (phoenix_db::ContinueOutcome::AlreadyContinued(_)
                | phoenix_db::ContinueOutcome::ParentNotContextExhausted { .. }) => {
                    panic!("{other:?}")
                }
            };
            let runtime = manager(&db);
            if busy {
                let state = ConvState::LlmRequesting { attempt: 1 };
                db.update_conversation_state(&next.id, &state)
                    .await
                    .unwrap();
                runtime.inject_handle_for_test(&next.id, state).await;
            }
            deliver_pass(&runtime, time(30)).await;
            if busy {
                let queue = db.get_steering_queue(&next.id).await.unwrap();
                assert_eq!(queue.len(), 1);
                assert_eq!(
                    queue[0].origin,
                    InputOrigin::ScheduledReminder {
                        reminder_id: reminder.id.clone()
                    }
                );
            } else {
                let target: String = sqlx::query_scalar(
                    "SELECT conversation_id FROM durable_turns WHERE client_turn_key=?1",
                )
                .bind(reminder.input_message_id())
                .fetch_one(db.pool())
                .await
                .unwrap();
                assert_eq!(target, next.id);
                assert_eq!(count(&db, &reminder).await, 1);
            }
            let members = db
                .product_conversation_member_ids(&source.id)
                .await
                .unwrap();
            db.delete_conversations_atomically(&members).await.unwrap();
            assert!(sqlx::query("PRAGMA foreign_key_check")
                .fetch_all(db.pool())
                .await
                .unwrap()
                .is_empty());
        }
    }
    #[tokio::test]
    async fn awaiting_user_and_approval_preserve_due_until_ordinary_admission_accepts() {
        let db = Database::open_in_memory().await.unwrap();
        let mut reminders = Vec::new();
        for (name, state) in [
            (
                "pending-question",
                ConvState::AwaitingUserResponse {
                    ask_message_id: None,
                    questions: vec![],
                    tool_use_id: "question".into(),
                    request_authority:
                        phoenix_core::domain::sm_state::QuestionRequestAuthority::new(),
                },
            ),
            (
                "pending-approval",
                ConvState::AwaitingTaskApproval {
                    task_file: "tasks/12345-p1-ready--example.md".into(),
                    title: "Example".into(),
                    priority: phoenix_core::task_source::Priority::P1,
                    plan: "Review".into(),
                    reviewed_proposal: None,
                },
            ),
        ] {
            let source = db
                .create_conversation(name, name, "/tmp", true, None, None)
                .await
                .unwrap();
            let reminder = save(&db, &source.id, "create").await;
            db.update_conversation_state(&source.id, &state)
                .await
                .unwrap();
            reminders.push((source, reminder));
        }
        let runtime = manager(&db);
        deliver_pass(&runtime, time(30)).await;
        assert_eq!(db.pending_due_reminders(None, 100).await.unwrap().len(), 2);
        for (source, reminder) in &reminders {
            let (rows, awaiting_admission) = db.reminder_overview(&source.id, 50).await.unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].id, reminder.id);
            assert_eq!(awaiting_admission, 1);
            assert_eq!(count(&db, reminder).await, 0);
            assert!(db.get_steering_queue(&source.id).await.unwrap().is_empty());
        }
        for (source, _) in &reminders {
            db.update_conversation_state(&source.id, &ConvState::Idle)
                .await
                .unwrap();
        }
        deliver_pass(&runtime, time(40)).await;
        deliver_pass(&manager(&db), time(50)).await;
        assert!(db
            .pending_due_reminders(None, 100)
            .await
            .unwrap()
            .is_empty());
        for (source, reminder) in &reminders {
            let (rows, awaiting_admission) = db.reminder_overview(&source.id, 50).await.unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].id, reminder.id);
            assert_eq!(awaiting_admission, 0);
            assert_eq!(count(&db, reminder).await, 1);
        }
    }
}

#[cfg(test)]
mod deadline_tests {
    use super::*;
    use phoenix_core::domain::reminder::{ReminderText, ReminderTimezone};

    fn time(value: i64) -> ReminderTimestampUs {
        ReminderTimestampUs::parse(value).unwrap()
    }
    #[tokio::test]
    async fn next_deadline_wait_is_bounded_and_elapsed_deadlines_use_existing_retry_cadence() {
        let db = phoenix_db::Database::open_in_memory().await.unwrap();
        db.create_conversation("deadline-wait", "wait", "/tmp", true, None, None)
            .await
            .unwrap();
        let runtime = Arc::new(RuntimeManager::new(
            db.clone(),
            Arc::new(phoenix_llm::ModelRegistry::new_empty()),
            crate::platform::PlatformCapability::None {
                details: "test".into(),
            },
            Arc::new(crate::tools::mcp::McpClientManager::new()),
            None,
        ));
        let maximum = Duration::from_secs(5);
        assert_eq!(next_wait(&runtime, time(10), maximum).await, maximum);
        db.create_reminder(&phoenix_db::CreateReminderInput {
            source_transcript_id: "deadline-wait".into(),
            source_message_id: "assistant-message".into(),
            source_tool_use_id: "create".into(),
            request_fingerprint: "a".repeat(64),
            text: ReminderText::parse("check").unwrap(),
            due_at_us: time(2_000_000),
            timezone: ReminderTimezone::parse("UTC").unwrap(),
            now_us: time(10),
        })
        .await
        .unwrap();
        assert_eq!(
            next_wait(&runtime, time(1_000_000), maximum).await,
            Duration::from_secs(1)
        );
        let retry = crate::runtime::direct_turn_worker::ERROR_RETRY_INTERVAL;
        assert_eq!(next_wait(&runtime, time(2_000_000), maximum).await, retry);
        assert_eq!(next_wait(&runtime, time(3_000_000), maximum).await, retry);
        assert_eq!(
            next_wait(&runtime, time(10), Duration::from_millis(20)).await,
            Duration::from_millis(20)
        );
        assert_eq!(
            next_wait(&runtime, time(3_000_000), Duration::from_millis(20)).await,
            Duration::from_millis(20)
        );
    }
}
