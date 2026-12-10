use super::*;
use phoenix_db::{MessageContent, MessageType};

fn message(id: &str) -> Message {
    Message {
        origin: InputOrigin::SubscriptionEvent {
            event_id: id.into(),
        },
        message_id: format!("message-{id}"),
        conversation_id: "recipient".into(),
        sequence_id: 1,
        message_type: MessageType::User,
        content: MessageContent::user("Original event\n  bytes: λ <>&\n"),
        display_data: None,
        usage_data: None,
        created_at: phoenix_time::utc_now(),
    }
}

#[tokio::test]
async fn ending_quotation_is_private_and_never_added_to_shared_original_diagnostic() {
    let (db, messages) = fixture(1).await;
    sqlx::query("INSERT INTO coordinator_watch_ending_evidence(event_id,response_state,response_message_id,digest_version,response_digest,excerpt,prose_bytes,capture_limit,input_message_id,origin_kind) VALUES ('event-0','captured','private-response',1,?1,'private ending quotation',24,1024,'private-input','user_api')")
        .bind("a".repeat(64)).execute(db.pool()).await.unwrap();
    let private = EventPresentations::load(&db, &messages).await;
    let private = serde_json::to_string(&private.enrich(&messages[0])).unwrap();
    assert!(private.contains("private ending quotation"));
    assert!(private.contains("private-input"));
    let shared =
        serde_json::to_string(&EventPresentations::redacted().enrich(&messages[0])).unwrap();
    assert!(!shared.contains("private ending quotation"));
    assert!(!shared.contains("private-input"));
    assert!(shared.contains("Original event"));
}

pub(crate) async fn fixture(count: usize) -> (Database, Vec<Message>) {
    let db = Database::open_in_memory().await.unwrap();
    let source = db
        .create_conversation("source", "source", "/tmp", true, None, None)
        .await
        .unwrap();
    db.watch_product_conversation(&source.product_conversation_id)
        .await
        .unwrap();
    let watch: i64 = sqlx::query_scalar(
        "SELECT id FROM coordinator_watches WHERE source_product_conversation_id = ?",
    )
    .bind(source.product_conversation_id.as_str())
    .fetch_one(db.pool())
    .await
    .unwrap();
    let mut messages = Vec::new();
    for n in 0..count {
        let id = format!("event-{n}");
        let state = ["pending", "accepted", "suppressed"][n % 3];
        sqlx::query("INSERT INTO coordinator_watch_events (event_id, watch_id, source_occurrence_kind, source_occurrence_id, source_generation, source_transcript_id, terminal_kind, occurred_at_us, delivery_state, accepted_transcript_id) VALUES (?, ?, 'creation', ?, 0, ?, 'completed', 123456789, ?, ?)")
            .bind(&id).bind(watch).bind(&id).bind(&source.id).bind(state)
            .bind((state == "accepted").then_some(&source.id)).execute(db.pool()).await.unwrap();
        messages.push(message(&id));
    }
    db.unwatch_product_conversation(&source.product_conversation_id)
        .await
        .unwrap();
    sqlx::query("UPDATE product_conversations SET ordinary_lifecycle = 'history' WHERE id = ?")
        .bind(source.product_conversation_id.as_str())
        .execute(db.pool())
        .await
        .unwrap();
    (db, messages)
}

#[tokio::test]
async fn remote_origins_never_receive_local_subscription_presentation() {
    use phoenix_core::domain::{
        instance_identity::InstanceId, product_conversation::ProductConversationId,
    };
    let (db, local) = fixture(1).await;
    let mut remote = local[0].clone();
    let instance_id = InstanceId::new();
    let product_conversation_id = ProductConversationId::parse("event-0").unwrap();
    let presentations = EventPresentations::load(&db, &local).await;
    assert!(matches!(
        presentations.for_message(&local[0]),
        Some(EventPresentation::Available(_))
    ));
    db.pool().close().await;
    for origin in [
        InputOrigin::RemoteApi { instance_id },
        InputOrigin::RemoteConversation {
            instance_id,
            product_conversation_id: product_conversation_id.clone(),
            transcript_id: "event-0".into(),
            source_call: None,
        },
        InputOrigin::RemoteCoordinator {
            instance_id,
            product_conversation_id,
            transcript_id: "event-0".into(),
            source_call: None,
        },
    ] {
        remote.origin = origin;
        assert!(presentations.for_message(&remote).is_none());
        let remote_only = EventPresentations::load(&db, [&remote]).await;
        assert!(remote_only.events.is_empty());
        assert!(matches!(
            remote_only.local_fallback,
            EventPresentationUnavailableReason::Missing
        ));
        assert!(matches!(
            remote_only.federated_fallback,
            EventPresentationUnavailableReason::Missing
        ));
        assert!(remote_only.for_message(&remote).is_none());
    }
}

#[tokio::test]
async fn caller_projects_every_event_across_400_boundary_and_historical_delivery_states() {
    let (db, messages) = fixture(401).await;
    for count in [400, 401] {
        let enriched = enrich_messages(&db, &messages[..count]).await;
        assert_eq!(enriched.len(), count);
        for (original, wire) in messages.iter().zip(enriched) {
            assert_eq!(
                wire.content,
                serde_json::to_value(&original.content).unwrap()
            );
            let Some(EventPresentation::Available(event)) = wire.event_presentation else {
                panic!("event omitted")
            };
            assert!(matches!(event.outcome, EventOutcome::TurnFinished));
            assert_eq!(event.occurred_at_us, 123_456_789);
        }
    }
}

#[tokio::test]
async fn missing_lookup_failed_and_shared_projections_keep_original_message() {
    let (db, mut messages) = fixture(1).await;
    messages.push(message("missing"));
    let missing = enrich_messages(&db, &messages).await;
    assert_eq!(missing.len(), 2);
    assert!(matches!(
        missing[1].event_presentation,
        Some(EventPresentation::Unavailable {
            reason: EventPresentationUnavailableReason::Missing,
            ..
        })
    ));
    let original = serde_json::to_value(&messages[0].content).unwrap();
    let shared = EventPresentations::redacted().enrich(&messages[0]);
    assert_eq!(shared.content, original);
    assert!(matches!(
        shared.event_presentation,
        Some(EventPresentation::Unavailable {
            reason: EventPresentationUnavailableReason::Redacted,
            ..
        })
    ));
    let shared_json = serde_json::to_value(shared).unwrap();
    assert!(shared_json["event_presentation"]
        .get("display_name")
        .is_none());
    db.pool().close().await;
    let failed = enrich_messages(&db, &messages).await;
    assert_eq!(failed.len(), 2);
    assert_eq!(failed[0].content, original);
    assert!(matches!(
        failed[0].event_presentation,
        Some(EventPresentation::Unavailable {
            reason: EventPresentationUnavailableReason::LookupFailed,
            ..
        })
    ));
}

#[test]
fn ordinary_message_serializes_explicit_null_and_all_outcomes_preserve_reasons() {
    let mut ordinary = message("not-event");
    ordinary.origin = InputOrigin::UserApi;
    let wire = serde_json::to_value(EventPresentations::redacted().enrich(&ordinary)).unwrap();
    assert_eq!(
        wire.get("event_presentation"),
        Some(&serde_json::Value::Null)
    );
    for (outcome, expected) in [
        (WatchOutcome::Completed, "turn_finished"),
        (
            WatchOutcome::Failed {
                reason: "exact\nreason".into(),
            },
            "failed",
        ),
        (
            WatchOutcome::CleanupFailed {
                reason: "exact\nreason".into(),
            },
            "cleanup_failed",
        ),
        (WatchOutcome::Cancelled, "cancelled"),
        (WatchOutcome::AwaitingUserResponse, "awaiting_user_response"),
        (WatchOutcome::AwaitingTaskApproval, "awaiting_task_approval"),
    ] {
        let event = WatchEventPresentation {
            ending_evidence: phoenix_db::WatchEndingEvidence::default(),
            event_id: "event".into(),
            product_conversation_id:
                phoenix_core::domain::product_conversation::ProductConversationId::parse("product")
                    .unwrap(),
            display_name: None,
            source_transcript_id: "source".into(),
            source_occurrence_kind: "creation".into(),
            source_occurrence_id: "occurrence".into(),
            source_generation: 0,
            outcome,
            occurred_at_us: 1,
            provenance: WatchEventProvenance::MandatoryCloseFailure,
        };
        let value = serde_json::to_value(EventPresentationPayload::from(event)).unwrap();
        assert_eq!(value["outcome"]["kind"], expected);
        if matches!(expected, "failed" | "cleanup_failed") {
            assert_eq!(value["outcome"]["reason"], "exact\nreason");
        }
        assert_eq!(value["display_name"], serde_json::Value::Null);
        assert_eq!(value["provenance"], "mandatory_close_failure");
    }
}

#[tokio::test]
async fn settling_message_carries_its_question_resolution_on_private_and_shared_wires() {
    use phoenix_core::domain::db_schema::{AskReference, QuestionOutcome, QuestionResolution};

    let db = Database::open_in_memory().await.unwrap();
    let conversation = db
        .create_conversation("c", "c", "/tmp", true, None, None)
        .await
        .unwrap();
    let ask = db
        .add_message(
            "ask",
            &conversation.id,
            &MessageContent::agent(vec![]),
            None,
            None,
        )
        .await
        .unwrap();
    let marker = Message {
        message_id: "marker".into(),
        conversation_id: conversation.id.clone(),
        sequence_id: 9,
        message_type: MessageType::System,
        content: MessageContent::system("marker"),
        origin: InputOrigin::SystemGenerated,
        display_data: Some(serde_json::json!({ "hidden": true })),
        usage_data: None,
        created_at: phoenix_time::utc_now(),
    };
    let request_authority = phoenix_core::domain::sm_state::QuestionRequestAuthority::new();
    db.update_conversation_state(
        &conversation.id,
        &phoenix_core::domain::sm_state::ConvState::AwaitingUserResponse {
            questions: vec![],
            tool_use_id: "tool".into(),
            ask_message_id: Some("ask".into()),
            request_authority: request_authority.clone(),
        },
    )
    .await
    .unwrap();
    let settled = db
        .settle_question(&phoenix_db::QuestionSettlementInput {
            message: marker.clone(),
            ask: AskReference {
                message_id: Some("ask".into()),
                tool_use_id: "tool".into(),
                request_authority: request_authority.clone(),
            },
            outcome: QuestionOutcome::Dismissed,
            state: phoenix_core::domain::sm_state::ConvState::Idle,
            state_updated_at: phoenix_time::utc_now(),
            replay_update: None,
            terminal: None,
        })
        .await;
    assert_eq!(
        settled.established(),
        Some(phoenix_db::QuestionSettlementOutcome::Committed)
    );
    let messages = [ask, marker];
    for presentations in [
        EventPresentations::load(&db, &messages).await,
        EventPresentations::load_shared(&db, &messages).await,
    ] {
        assert_eq!(presentations.enrich(&messages[0]).question_resolution, None);
        assert_eq!(
            presentations.enrich(&messages[1]).question_resolution,
            Some(QuestionResolution {
                ask_message_id: "ask".into(),
                outcome: QuestionOutcome::Dismissed,
            })
        );
    }
}
