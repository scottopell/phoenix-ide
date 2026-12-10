use super::*;
use crate::runtime::traits::DatabaseStorage;
use phoenix_core::domain::sm_event::{
    DirectTurnAttemptAuthority, PreparedDirectTurnDelivery, PreparedDirectTurnPayload,
    SubmittedDirectTurnExpansionPolicy, SubmittedDirectTurnIdentity,
};
use phoenix_db::workflow::{AcceptAuthoritativeTurn, ClaimAuthoritativeTurnInput};
use phoenix_workflow::{
    AcceptedDisposition, ClientTurnKey, ConversationAuthority, LeaseExpiry, PreparedTurn,
    ProcessIncarnation, Timestamp, TurnOutcome,
};

/// A runtime was away for longer than its claim lasts, so the worker sent the turn's
/// event twice, under two attempts. On a real database only the second may start it.
#[tokio::test]
#[allow(clippy::too_many_lines)] // One turn, claimed twice, from acceptance to launch.
async fn a_reclaimed_turns_first_event_asks_the_model_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("reclaimed.db");
    let db = crate::db::Database::open_migrated_for_test(path.to_str().unwrap())
        .await
        .unwrap();
    db.create_conversation("turn", "turn", "/tmp", true, None, None)
        .await
        .unwrap();
    let payload = PreparedDirectTurnPayload::from_parts(
        SubmittedDirectTurnIdentity {
            origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
            text: "hello".into(),
            images: vec![],
            files: vec![],
            message_id: "message".into(),
            user_agent: None,
            skill_invocation: None,
            expansion_policy: SubmittedDirectTurnExpansionPolicy::ExpandReferences,
        },
        PreparedDirectTurnDelivery {
            text: "hello".into(),
            llm_text: None,
            images: vec![],
            files: vec![],
            user_agent: None,
            skill_invocation: None,
        },
    );
    let conversation = ConversationAuthority("turn".into());
    let repo = db.workflow_repository();
    let now = u64::try_from(phoenix_time::utc_now().timestamp()).unwrap();
    let created = repo
        .accept_authoritative_turn(&AcceptAuthoritativeTurn {
            client_key: ClientTurnKey::new("key").unwrap(),
            prepared: PreparedTurn::from_exact_payload(
                &conversation,
                payload.to_exact_bytes().unwrap(),
            ),
            disposition: AcceptedDisposition::Runtime,
            accepted_at: Timestamp(now),
        })
        .await
        .established()
        .expect("acceptance durability is established")
        .unwrap();
    let TurnOutcome::Created { turn_id, .. } = created.outcome else {
        panic!("expected created turn")
    };
    let workflow_id = repo.workflow_id_for_turn(turn_id).await.unwrap().unwrap();
    let mut events = Vec::new();
    for claimed_at in [now - 60, now] {
        let authority = repo
            .claim_authoritative_turn(&ClaimAuthoritativeTurnInput {
                turn_id,
                workflow_id,
                process_incarnation: ProcessIncarnation(1),
                now: Timestamp(claimed_at),
                lease_until: LeaseExpiry(claimed_at + 30),
            })
            .await
            .unwrap()
            .authority
            .unwrap();
        events.push(Event::AuthoritativeUserMessage {
            payload: payload.clone(),
            authority: DirectTurnAttemptAuthority::new(
                authority.workflow_id.0,
                turn_id.0,
                authority.effect_id.0,
                authority.attempt_id.0,
                authority.declared_workflow_version.0,
                authority.generation.0,
                authority.process_incarnation.0,
            ),
        });
    }
    let (events_tx, receiver) = mpsc::channel(16);
    let mut runtime = ConversationRuntime::new(
        ConvContext::new(
            "turn",
            std::path::PathBuf::from("/tmp"),
            "test-model",
            200_000,
            16_384,
            Some("anthropic".into()),
        ),
        ConvState::Idle,
        DatabaseStorage::new(db.clone()),
        Arc::new(MockLlmClient::new("test-model")),
        Arc::new(crate::runtime::testing::MockToolExecutor::new()),
        Arc::new(BrowserSessionManager::default()),
        Arc::new(crate::tools::BashHandleRegistry::new()),
        Arc::new(crate::tools::TmuxRegistry::new()),
        Arc::new(ModelRegistry::new_empty()),
        crate::terminal::ActiveTerminals::new(),
        receiver,
        events_tx,
        SseBroadcaster::new(128, 0),
    );
    let current = events.pop().unwrap();
    let replaced = events.pop().unwrap();

    Box::pin(runtime.process_event(replaced.clone()))
        .await
        .unwrap();
    assert!(matches!(runtime.state, ConvState::Idle));
    assert!(runtime.llm_task_handle.is_none());
    assert!(db.get_messages("turn").await.unwrap().is_empty());

    Box::pin(runtime.process_event(current)).await.unwrap();
    assert!(runtime.llm_task_handle.is_some());
    assert_eq!(db.get_messages("turn").await.unwrap().len(), 1);

    let asked = runtime.llm_task_handle.as_ref().unwrap().id();
    assert!(Box::pin(runtime.process_event(replaced)).await.is_err());
    assert_eq!(runtime.llm_task_handle.as_ref().unwrap().id(), asked);
    assert_eq!(db.get_messages("turn").await.unwrap().len(), 1);
}
