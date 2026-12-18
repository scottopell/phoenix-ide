use super::{
    observe_allowance, LivenessBlocker, LivenessCandidate, LivenessObservation,
    LivenessSuppression, Quiescence,
};
use crate::workflow::{
    AcceptAuthoritativeTurn, AtomicContinuationSettlementInput, ClaimAuthoritativeTurnInput,
    DirectTurnTerminalObligationInput, MaterializeAuthoritativeTurnInput,
    MaterializeAuthoritativeTurnOutcome, PersistedConversationProjection,
    TerminalizeAuthoritativeTurnInput, WorkflowRepository,
};
use crate::{
    ContinueOutcome, CreateReminderInput, Database, DbError, DbResult, ExecutionOccurrenceTerminal,
    NewContinuationDispatchIntent,
};
use phoenix_core::domain::db_schema::{
    ConvState, Conversation, ErrorKind, InputOrigin, Message, MessageContent, SourceToolCall,
};
use phoenix_core::domain::llm_types::ContentBlock;
use phoenix_core::domain::provider_replay::ProviderReplaySettlement;
use phoenix_core::domain::reminder::{ReminderText, ReminderTimestampUs, ReminderTimezone};
use phoenix_core::domain::sm_event::{
    PreparedDirectTurnDelivery, PreparedDirectTurnPayload, SteerEntry,
    SubmittedDirectTurnExpansionPolicy, SubmittedDirectTurnIdentity,
};
use phoenix_workflow::{
    AcceptedDisposition, CancellationSource, ClientTurnKey, ConversationAuthority, LeaseExpiry,
    PreparedTurn, ProcessIncarnation, Timestamp, TurnAuthorityId, TurnCommand, TurnOutcome,
    TurnStep, TurnTerminal,
};

const DISCOVERY_TIME: i64 = 100;

fn time(us: i64) -> ReminderTimestampUs {
    ReminderTimestampUs::parse(us).unwrap()
}

async fn global_ember(db: &Database) -> Conversation {
    db.get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
        .await
        .unwrap()
}

async fn discover(db: &Database, now: i64) -> Option<(LivenessCandidate, Option<LivenessBlocker>)> {
    match db.observe_ember_liveness(time(now), true).await.unwrap() {
        LivenessObservation::Suppressed(_) => None,
        LivenessObservation::Eligible(candidate) => Some((candidate, None)),
        LivenessObservation::Covered(blocker) => {
            match observe_allowance(&mut db.pool().acquire().await.unwrap())
                .await
                .unwrap()
            {
                Ok(candidate) => Some((candidate, Some(blocker))),
                Err(reason) => {
                    panic!("fixture lost its allowance without executing work: {reason:?}")
                }
            }
        }
    }
}

async fn ready(db: &Database) -> LivenessCandidate {
    let (candidate, blocker) = discover(db, DISCOVERY_TIME)
        .await
        .expect("genuine settled work should earn a reconciliation allowance");
    assert_eq!(blocker, None);
    candidate
}

fn input(transcript: &str, key: &str, origin: InputOrigin) -> AcceptAuthoritativeTurn {
    let text = "Follow up on the existing work.";
    let prepared = PreparedDirectTurnPayload::from_parts(
        SubmittedDirectTurnIdentity {
            message_id: key.into(),
            origin,
            text: text.into(),
            images: vec![],
            files: vec![],
            user_agent: None,
            skill_invocation: None,
            expansion_policy: SubmittedDirectTurnExpansionPolicy::LiteralText,
        },
        PreparedDirectTurnDelivery {
            text: text.into(),
            llm_text: None,
            images: vec![],
            files: vec![],
            user_agent: None,
            skill_invocation: None,
        },
    );
    AcceptAuthoritativeTurn {
        client_key: ClientTurnKey::new(key).unwrap(),
        prepared: PreparedTurn::from_exact_payload(
            &ConversationAuthority(transcript.into()),
            prepared.to_exact_bytes().unwrap(),
        ),
        disposition: AcceptedDisposition::Runtime,
        accepted_at: Timestamp(10),
    }
}

fn reconciliation_input(candidate: &LivenessCandidate) -> AcceptAuthoritativeTurn {
    input(
        candidate.transcript_id(),
        &candidate.input_id(),
        InputOrigin::SystemGenerated,
    )
}

async fn reconcile(
    repo: &WorkflowRepository,
    input: &AcceptAuthoritativeTurn,
    candidate: &LivenessCandidate,
    now: i64,
) -> DbResult<TurnStep> {
    repo.accept_ember_liveness_turn(input, candidate, time(now), true)
        .await
        .established()
        .expect("DB must classify reconciliation acceptance")
}

fn created(step: &TurnStep) -> TurnAuthorityId {
    let TurnOutcome::Created { turn_id, .. } = step.outcome else {
        panic!("expected fresh direct acceptance, got {step:?}");
    };
    turn_id
}

async fn materialize(
    repo: &WorkflowRepository,
    input: &AcceptAuthoritativeTurn,
    turn_id: TurnAuthorityId,
    sequence_id: i64,
) -> Message {
    let workflow_id = repo.workflow_id_for_turn(turn_id).await.unwrap().unwrap();
    let claim = repo
        .claim_authoritative_turn(&ClaimAuthoritativeTurnInput {
            turn_id,
            workflow_id,
            process_incarnation: ProcessIncarnation(1),
            now: Timestamp(20),
            lease_until: LeaseExpiry(50),
        })
        .await
        .unwrap();
    let outcome = repo
        .materialize_authoritative_turn(&MaterializeAuthoritativeTurnInput {
            turn_id,
            authority: claim
                .authority
                .expect("fresh direct turn must be claimable"),
            prepared: PreparedDirectTurnPayload::from_exact_bytes(input.prepared.payload())
                .unwrap(),
            sequence_id,
            created_at: Timestamp(20),
            accepted_state: ConvState::LlmRequesting { attempt: 1 },
            state_updated_at: phoenix_time::utc_now(),
            now: Timestamp(20),
        })
        .await
        .established()
        .unwrap();
    let MaterializeAuthoritativeTurnOutcome::Materialized(materialization) = outcome else {
        panic!("expected a newly materialized input, got {outcome:?}");
    };
    assert_eq!(materialization.generation, 0);
    *materialization.message
}

async fn begin_genuine(
    repo: &WorkflowRepository,
    transcript: &str,
    key: &str,
    sequence_id: i64,
) -> (TurnAuthorityId, Message) {
    let input = input(transcript, key, InputOrigin::UserApi);
    let turn_id = created(
        &repo
            .accept_authoritative_turn(&input)
            .await
            .established()
            .unwrap()
            .unwrap(),
    );
    let message = materialize(repo, &input, turn_id, sequence_id).await;
    assert_eq!(message.origin, InputOrigin::UserApi);
    (turn_id, message)
}

async fn settle(repo: &WorkflowRepository, command: TurnCommand, state: ConvState) {
    let step = repo
        .terminalize_authoritative_turn(&TerminalizeAuthoritativeTurnInput {
            command,
            projection: Some(PersistedConversationProjection {
                state,
                state_updated_at: phoenix_time::utc_now(),
            }),
            provider_replay_settlement: ProviderReplaySettlement::Preserve,
        })
        .await
        .unwrap();
    assert!(matches!(step.outcome, TurnOutcome::Terminal { .. }));
}

async fn complete(repo: &WorkflowRepository, turn_id: TurnAuthorityId) {
    settle(
        repo,
        TurnCommand::Complete {
            turn_id,
            expected_generation: 0,
        },
        ConvState::Idle,
    )
    .await;
}

async fn earn(db: &Database, transcript: &str) -> LivenessCandidate {
    assert!(discover(db, DISCOVERY_TIME).await.is_none());
    let repo = db.workflow_repository();
    let (turn_id, source) = begin_genuine(&repo, transcript, "genuine-work", 1).await;
    assert!(discover(db, DISCOVERY_TIME).await.is_none());
    complete(&repo, turn_id).await;
    let candidate = ready(db).await;
    assert_eq!(candidate.source_message_id, source.message_id);
    candidate
}

async fn assistant_call(db: &Database, transcript: &str, id: &str, choice: &str) {
    use phoenix_core::domain::sm_state::{AssistantMessage, ToolCall, ToolInput};
    let call_id = format!("call-{id}");
    let name = super::QUIESCENCE_TOOL_NAME;
    let input = serde_json::json!({ "disposition": choice });
    let current_tool = ToolCall::new(
        call_id.clone(),
        ToolInput::Unknown {
            name: name.into(),
            input: input.clone(),
        },
    );
    db.update_conversation_state(
        transcript,
        &ConvState::ToolExecuting {
            current_tool,
            remaining_tools: Vec::new(),
            completed_results: Vec::new(),
            pending_sub_agents: Vec::new(),
            assistant_message: AssistantMessage {
                message_id: id.into(),
                content: vec![ContentBlock::tool_use(call_id, name, input)],
                ..AssistantMessage::default()
            },
        },
    )
    .await
    .unwrap();
}

async fn declare(
    db: &Database,
    transcript: &str,
    assistant: &str,
    disposition: Quiescence,
) -> bool {
    let call = SourceToolCall {
        message_id: assistant.into(),
        tool_use_id: format!("call-{assistant}"),
    };
    db.declare_ember_quiescence(transcript, &call, disposition)
        .await
        .established()
        .unwrap()
        .unwrap()
}

fn steering() -> SteerEntry {
    SteerEntry {
        message_id: "new-steering".into(),
        origin: InputOrigin::UserApi,
        text: "Act on this new input.".into(),
        llm_text: None,
        images: vec![],
        files: vec![],
        user_agent: None,
        skill_invocation: None,
    }
}

async fn drain_steering(db: &Database, transcript: &str, entry: SteerEntry, seq: i64) -> Message {
    let now = phoenix_time::utc_now();
    let content = MessageContent::user(entry.text);
    let source = Message {
        message_id: entry.message_id,
        conversation_id: transcript.into(),
        sequence_id: seq,
        origin: entry.origin,
        message_type: content.message_type(),
        content,
        display_data: None,
        usage_data: None,
        created_at: now,
    };
    db.commit_steering_drain(
        transcript,
        std::slice::from_ref(&source),
        &ConvState::LlmRequesting { attempt: 1 },
        now,
    )
    .await
    .unwrap();
    source
}

#[tokio::test]
async fn quiescence_from_a_still_owned_turn_cannot_override_newer_materialized_steering() {
    let db = Database::open_in_memory().await.unwrap();
    let ember = global_ember(&db).await;
    let repo = db.workflow_repository();
    let (turn_id, _) = begin_genuine(&repo, &ember.id, "direct-work", 1).await;
    assistant_call(&db, &ember.id, "delayed-call", "done").await;
    let entry = steering();
    db.append_steering_entry(&ember.id, &entry, "new-steering-fingerprint")
        .await
        .unwrap();
    let steering_source = drain_steering(&db, &ember.id, entry, 3).await;
    assert!(repo
        .load_authoritative_turn(turn_id)
        .await
        .unwrap()
        .unwrap()
        .owns_conversation());
    assert!(!declare(&db, &ember.id, "delayed-call", Quiescence::Done).await);
    assistant_call(&db, &ember.id, "current-call", "wait").await;
    assert!(declare(&db, &ember.id, "current-call", Quiescence::Waiting).await);
    repo.terminalize_authoritative_turn_with_occurrence(
        &TerminalizeAuthoritativeTurnInput {
            command: TurnCommand::Complete {
                turn_id,
                expected_generation: 0,
            },
            projection: Some(PersistedConversationProjection {
                state: ConvState::Idle,
                state_updated_at: phoenix_time::utc_now(),
            }),
            provider_replay_settlement: ProviderReplaySettlement::Preserve,
        },
        Some(&steering_source.message_id),
    )
    .await
    .unwrap();
    assert!(discover(&db, DISCOVERY_TIME).await.is_none());
}

#[tokio::test]
async fn watched_direct_stop_is_not_masked_by_its_adopted_steering() {
    let db = Database::open_in_memory().await.unwrap();
    let ember = global_ember(&db).await;
    let prior = earn(&db, &ember.id).await;
    let worker = db
        .create_conversation("watched-stop", "Worker", "/tmp", true, None, None)
        .await
        .unwrap();
    db.watch_product_conversation(&worker.product_conversation_id)
        .await
        .unwrap();
    let repo = db.workflow_repository();
    let (turn_id, _) = begin_genuine(&repo, &worker.id, "direct", 1).await;
    let entry = steering();
    db.append_steering_entry(&worker.id, &entry, "watched-steering-fingerprint")
        .await
        .unwrap();
    drain_steering(&db, &worker.id, entry, 2).await;
    assert_eq!(
        discover(&db, DISCOVERY_TIME).await.unwrap().1,
        Some(LivenessBlocker::WatchedExecution)
    );
    repo.persist_terminal_obligation(&DirectTurnTerminalObligationInput {
        turn_id,
        expected_generation: 0,
        terminal: TurnTerminal::CancelledWithSource {
            source: CancellationSource::OwnerAuthenticatedStop,
        },
        projection: PersistedConversationProjection {
            state: ConvState::Idle,
            state_updated_at: phoenix_time::utc_now(),
        },
        response_message_id: None,
    })
    .await
    .unwrap();
    assert!(matches!(
        db.get_conversation(&worker.id).await.unwrap().state,
        ConvState::LlmRequesting { .. }
    ));
    assert_eq!(ready(&db).await, prior);
}

#[tokio::test]
async fn committed_steering_stop_wins_even_before_the_cancelling_phase_is_saved() {
    let db = Database::open_in_memory().await.unwrap();
    let ember = global_ember(&db).await;
    let entry = steering();
    db.append_steering_entry(&ember.id, &entry, "steering-stop-fingerprint")
        .await
        .unwrap();
    drain_steering(&db, &ember.id, entry, 1).await;
    assistant_call(&db, &ember.id, "stopped-call", "wait").await;
    sqlx::query("INSERT INTO execution_cancel_observations(conversation_id) VALUES (?1)")
        .bind(&ember.id)
        .execute(db.pool())
        .await
        .unwrap();
    assert!(matches!(
        db.get_conversation(&ember.id).await.unwrap().state,
        ConvState::ToolExecuting { .. }
    ));
    assert!(!declare(&db, &ember.id, "stopped-call", Quiescence::Waiting).await);
}

#[tokio::test]
async fn exact_quiescence_suppresses_its_work_and_new_input_gets_its_own_allowance() {
    let db = Database::open_in_memory().await.unwrap();
    let ember = global_ember(&db).await;
    let repo = db.workflow_repository();
    let (first, first_source) = begin_genuine(&repo, &ember.id, "first-work", 1).await;
    assistant_call(&db, &ember.id, "first-call", "done").await;
    assert!(!declare(&db, &ember.id, &first_source.message_id, Quiescence::Done).await);
    let wrong_call = SourceToolCall {
        message_id: "first-call".into(),
        tool_use_id: "not-the-current-call".into(),
    };
    assert!(!db
        .declare_ember_quiescence(&ember.id, &wrong_call, Quiescence::Done)
        .await
        .established()
        .unwrap()
        .unwrap());
    assert!(declare(&db, &ember.id, "first-call", Quiescence::Done).await);
    complete(&repo, first).await;
    assert!(discover(&db, DISCOVERY_TIME).await.is_none());
    assert!(!declare(&db, &ember.id, "first-call", Quiescence::Done).await);

    let (next, _) = begin_genuine(&repo, &ember.id, "next-work", 3).await;
    assistant_call(&db, &ember.id, "next-call", "wait").await;
    assert!(!declare(&db, &ember.id, "first-call", Quiescence::Done).await);
    assert!(declare(&db, &ember.id, "next-call", Quiescence::Waiting).await);
    complete(&repo, next).await;
    assert!(discover(&db, DISCOVERY_TIME).await.is_none());

    let (fresh, source) = begin_genuine(&repo, &ember.id, "fresh-work", 5).await;
    complete(&repo, fresh).await;
    assert_eq!(ready(&db).await.source_message_id, source.message_id);
}

#[tokio::test]
async fn subsequent_stop_or_failure_does_not_leave_an_earlier_allowance() {
    for stop in [true, false] {
        let db = Database::open_in_memory().await.unwrap();
        let ember = global_ember(&db).await;
        let prior = earn(&db, &ember.id).await;
        let repo = db.workflow_repository();
        let (turn_id, source) = begin_genuine(&repo, &ember.id, "later-work", 2).await;
        if !stop {
            assistant_call(&db, &ember.id, "before-failure", "wait").await;
            assert!(declare(&db, &ember.id, "before-failure", Quiescence::Waiting).await);
        }
        let (command, state) = if stop {
            (
                TurnCommand::CancelWithSource {
                    turn_id,
                    expected_generation: 0,
                    source: CancellationSource::OwnerAuthenticatedStop,
                },
                ConvState::Idle,
            )
        } else {
            (
                TurnCommand::Fail {
                    turn_id,
                    expected_generation: 0,
                    reason: "provider failed".into(),
                },
                ConvState::Error {
                    message: "provider failed".into(),
                    error_kind: ErrorKind::ServerError,
                    resets_at: None,
                },
            )
        };
        settle(&repo, command, state).await;
        assert!(discover(&db, DISCOVERY_TIME).await.is_none(), "stop={stop}");
        let reason = if stop {
            LivenessSuppression::Stopped
        } else {
            LivenessSuppression::Failed
        };
        assert!(
            matches!(db.observe_ember_liveness(time(DISCOVERY_TIME), true).await.unwrap(),
            LivenessObservation::Suppressed(actual) if actual == reason)
        );
        let recorded_source: String =
            sqlx::query_scalar("SELECT source_message_id FROM ember_liveness_allowances")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(recorded_source, source.message_id);
        assert!(matches!(
            reconcile(&repo, &reconciliation_input(&prior), &prior, DISCOVERY_TIME).await,
            Err(DbError::EmberLivenessStale)
        ));
    }
}

#[tokio::test]
async fn steering_accepted_after_discovery_wins_and_earns_only_after_settling() {
    let db = Database::open_in_memory().await.unwrap();
    let ember = global_ember(&db).await;
    let prior = earn(&db, &ember.id).await;
    let entry = steering();
    db.append_steering_entry(&ember.id, &entry, "new-steering-fingerprint")
        .await
        .unwrap();
    let repo = db.workflow_repository();
    assert!(matches!(
        reconcile(&repo, &reconciliation_input(&prior), &prior, DISCOVERY_TIME).await,
        Err(DbError::EmberLivenessBlocked(
            LivenessBlocker::SteeringQueued
        ))
    ));
    assert_eq!(
        discover(&db, DISCOVERY_TIME).await,
        Some((prior, Some(LivenessBlocker::SteeringQueued)))
    );

    let source = drain_steering(&db, &ember.id, entry, 2).await;
    assert!(db
        .settle_execution_occurrence(
            &ember.id,
            &source.message_id,
            &ExecutionOccurrenceTerminal::Completed,
            &ConvState::Idle,
        )
        .await
        .unwrap());
    assert_eq!(ready(&db).await.source_message_id, source.message_id);
}

#[tokio::test]
async fn reminder_created_after_discovery_wins_both_before_and_at_its_due_time() {
    let db = Database::open_in_memory().await.unwrap();
    let ember = global_ember(&db).await;
    let prior = earn(&db, &ember.id).await;
    let reminder = db
        .create_reminder(&CreateReminderInput {
            source_transcript_id: ember.id.clone(),
            source_message_id: prior.source_message_id.clone(),
            source_tool_use_id: "schedule-check-in".into(),
            request_fingerprint: "a".repeat(64),
            text: ReminderText::parse("Check in on the outstanding work").unwrap(),
            due_at_us: time(110),
            timezone: ReminderTimezone::parse("America/New_York").unwrap(),
            now_us: time(DISCOVERY_TIME),
        })
        .await
        .unwrap();
    let repo = db.workflow_repository();
    let input = reconciliation_input(&prior);
    for (now, expected) in [
        (DISCOVERY_TIME, LivenessBlocker::FutureReminder),
        (110, LivenessBlocker::DueReminder),
    ] {
        assert!(matches!(
            reconcile(&repo, &input, &prior, now).await,
            Err(DbError::EmberLivenessBlocked(actual)) if actual == expected
        ));
    }
    db.cancel_reminder(&ember.id, &reminder.id, reminder.revision, time(110))
        .await
        .unwrap();
    assert_eq!(ready(&db).await, prior);
    created(&reconcile(&repo, &input, &prior, 110).await.unwrap());
}

async fn commit_summary(db: &Database, ember: &Conversation, input_seq: i64) -> Conversation {
    let repo = db.workflow_repository();
    let (turn_id, _) = begin_genuine(&repo, &ember.id, "before-compaction", input_seq).await;
    let summary = "Outstanding work";
    let operation_id = "ember-checkpoint";
    db.update_conversation_state(
        &ember.id,
        &ConvState::AwaitingContinuation {
            request: phoenix_core::domain::sm_state::ContinuationSummaryRequest {
                operation_id: operation_id.into(),
                rejected_tool_calls: Vec::new(),
                attempt: 1,
            },
        },
    )
    .await
    .unwrap();
    let content = MessageContent::continuation(summary);
    let now = phoenix_time::utc_now();
    let outcome = repo
        .settle_continuation_direct_turn_atomically(&AtomicContinuationSettlementInput {
            conversation_id: ember.id.clone(),
            operation_id: operation_id.into(),
            message: Message {
                origin: InputOrigin::SystemGenerated,
                message_id: format!("continuation-{}-{operation_id}", ember.id),
                conversation_id: ember.id.clone(),
                sequence_id: input_seq + 1,
                message_type: content.message_type(),
                content,
                display_data: None,
                usage_data: None,
                created_at: now,
            },
            completed_state: ConvState::ContextExhausted {
                summary: summary.into(),
            },
            state_updated_at: now,
            command: TurnCommand::Fail {
                turn_id,
                expected_generation: 0,
                reason: "context exhausted".into(),
            },
        })
        .await
        .unwrap();
    assert_eq!(outcome, crate::ContinuationCommitOutcome::Applied);
    rotate_head(db, ember).await
}

async fn rotate_head(db: &Database, ember: &Conversation) -> Conversation {
    let (outcome, _) = db
        .continue_conversation_with_intent(
            &ember.id,
            NewContinuationDispatchIntent::generated_predecessor_context(
                ClientTurnKey::new("successor-opening").unwrap(),
                "Outstanding work".into(),
            ),
        )
        .await
        .unwrap();
    let ContinueOutcome::Created(successor) = outcome else {
        panic!("expected a new Ember head, got {outcome:?}");
    };
    assert_eq!(
        successor.product_conversation_id,
        ember.product_conversation_id
    );
    successor
}

#[tokio::test]
async fn continuation_keeps_the_allowance_but_fences_the_old_head_and_defers_to_opening() {
    let db = Database::open_in_memory().await.unwrap();
    let ember = global_ember(&db).await;
    let prior = earn(&db, &ember.id).await;
    db.update_conversation_state(
        &ember.id,
        &ConvState::ContextExhausted {
            summary: "Outstanding work".into(),
        },
    )
    .await
    .unwrap();
    let successor = rotate_head(&db, &ember).await;
    let repo = db.workflow_repository();
    assert!(matches!(
        reconcile(&repo, &reconciliation_input(&prior), &prior, DISCOVERY_TIME).await,
        Err(DbError::EmberLivenessStale)
    ));
    let (retained, blocker) = discover(&db, DISCOVERY_TIME).await.unwrap();
    assert_eq!(retained.transcript_id(), successor.id);
    assert_eq!(retained.input_id(), prior.input_id());
    assert_eq!(blocker, Some(LivenessBlocker::ContinuationOpening));
    assert!(matches!(
        reconcile(
            &repo,
            &reconciliation_input(&retained),
            &retained,
            DISCOVERY_TIME
        )
        .await,
        Err(DbError::EmberLivenessBlocked(
            LivenessBlocker::ContinuationOpening
        ))
    ));
}

#[tokio::test]
async fn newer_genuine_work_exhaustion_neither_leaves_nor_earns_an_allowance() {
    for previously_earned in [false, true] {
        let db = Database::open_in_memory().await.unwrap();
        let ember = global_ember(&db).await;
        if previously_earned {
            earn(&db, &ember.id).await;
        }
        commit_summary(&db, &ember, 3).await;
        assert!(matches!(
            db.observe_ember_liveness(time(DISCOVERY_TIME), true)
                .await
                .unwrap(),
            LivenessObservation::Suppressed(LivenessSuppression::Failed)
        ));
    }
}

#[tokio::test]
async fn acceptance_rolls_back_the_allowance_and_direct_turn_together() {
    let db = Database::open_in_memory().await.unwrap();
    let ember = global_ember(&db).await;
    let candidate = earn(&db, &ember.id).await;
    let input = reconciliation_input(&candidate);
    let repo = db.workflow_repository();
    assert!(matches!(
        repo.accept_authoritative_turn(&input)
            .await
            .established()
            .unwrap(),
        Err(DbError::EmberLivenessStale)
    ));
    sqlx::query(
        "CREATE TRIGGER cut_ember_acceptance AFTER INSERT ON durable_turns
         WHEN NEW.origin_kind = 'system_generated'
         BEGIN
             SELECT CASE WHEN EXISTS (
                 SELECT 1 FROM ember_liveness_allowances a
                 JOIN conversations c ON c.product_conversation_id = a.product_conversation_id
                 WHERE c.id = NEW.conversation_id AND a.disposition = 'spent'
             ) THEN RAISE(ABORT, 'test cut after allowance spend')
               ELSE RAISE(ABORT, 'test cut did not observe spent allowance') END;
         END",
    )
    .execute(db.pool())
    .await
    .unwrap();
    let error = reconcile(&repo, &input, &candidate, DISCOVERY_TIME)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("test cut after allowance spend"),
        "{error}"
    );
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM durable_turns WHERE client_turn_key = ?1")
            .bind(input.client_key.as_str())
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(count, 0);
    assert_eq!(ready(&db).await, candidate);
    sqlx::query("DROP TRIGGER cut_ember_acceptance")
        .execute(db.pool())
        .await
        .unwrap();
    created(
        &reconcile(&repo, &input, &candidate, DISCOVERY_TIME)
            .await
            .unwrap(),
    );
}

#[tokio::test]
async fn concurrent_acceptance_commits_once_and_restart_dispatches_only_that_turn() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ember-liveness.db");
    let path = path.to_str().unwrap();
    let db = Database::open_migrated_for_test(path).await.unwrap();
    let ember = global_ember(&db).await;
    let candidate = earn(&db, &ember.id).await;
    let input = reconciliation_input(&candidate);
    let repo = db.workflow_repository();
    let (left, right) = tokio::join!(
        reconcile(&repo, &input, &candidate, DISCOVERY_TIME),
        reconcile(&repo, &input, &candidate, DISCOVERY_TIME),
    );
    let turn_id = match (left, right) {
        (Ok(winner), Err(DbError::EmberLivenessStale))
        | (Err(DbError::EmberLivenessStale), Ok(winner)) => created(&winner),
        outcomes => panic!("expected one committed acceptance and one stale attempt: {outcomes:?}"),
    };
    drop(repo);
    db.pool().close().await;
    drop(db);

    let db = Database::open(path).await.unwrap();
    assert!(discover(&db, DISCOVERY_TIME).await.is_none());
    let repo = db.workflow_repository();
    let pending = repo
        .list_discoverable_accepted_runtime_direct_turns(None, 10)
        .await
        .unwrap();
    let [queued] = pending.candidates.as_slice() else {
        panic!("expected one durable reconciliation input, got {pending:?}");
    };
    assert_eq!(queued.turn_id, turn_id);
    assert_eq!(queued.conversation, *input.conversation());
    assert_eq!(queued.prepared, input.prepared);
    let message = materialize(&repo, &input, turn_id, 2).await;
    assert_eq!(message.origin, InputOrigin::SystemGenerated);
    complete(&repo, turn_id).await;
    assert!(discover(&db, DISCOVERY_TIME).await.is_none());
    assert!(matches!(
        reconcile(&repo, &input, &candidate, DISCOVERY_TIME).await,
        Err(DbError::EmberLivenessStale)
    ));
}
