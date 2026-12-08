//! Two-instance end-to-end coverage of federated wait events (`terminal_and_waits_v2`).

use super::*;
use phoenix_core::domain::sm_state::{ConvState, QuestionRequestAuthority, UserQuestion};
use phoenix_db::federation_subscriptions::{
    RemoteNotificationDisposition, RemoteSubscription, RemoteSuppressionReason,
};

fn task_wait() -> ConvState {
    ConvState::AwaitingTaskApproval {
        task_file: "tasks/12345-p1-ready--example.md".into(),
        title: "PEER-AUTHORED-TITLE".into(),
        priority: phoenix_core::task_source::Priority::P1,
        plan: "PEER-AUTHORED-PLAN".into(),
        reviewed_proposal: None,
    }
}

fn question_wait(authority: QuestionRequestAuthority) -> ConvState {
    ConvState::AwaitingUserResponse {
        ask_message_id: None,
        tool_use_id: "question-tool".into(),
        request_authority: authority,
        questions: vec![UserQuestion {
            question: "PEER-AUTHORED-QUESTION".into(),
            header: "Choice".into(),
            options: vec![],
            multi_select: false,
        }],
    }
}

async fn set_state(instance: &TestInstance, transcript: &str, state: &ConvState) {
    instance
        .state
        .db
        .update_conversation_state(transcript, state)
        .await
        .unwrap();
}

async fn watch(
    a: &TestInstance,
    peer: &phoenix_db::FederationPeerConnection,
    product: &ProductConversationId,
) -> RemoteSubscription {
    create_saved_peer_subscription(
        &a.state.db,
        &crate::api::federation::resolve_saved_peer_for_test(
            &a.state.db,
            &peer.peer_instance_id.to_string(),
        )
        .await
        .unwrap(),
        product.clone(),
        None,
    )
    .await
    .unwrap()
    .subscription
}

/// The text the Coordinator received for one admitted notification, from either delivery path.
async fn coordinator_text(a: &TestInstance, admission_id: &str) -> String {
    let steering: Option<String> =
        sqlx::query_scalar("SELECT text FROM steering_messages WHERE message_id = ?1")
            .bind(admission_id)
            .fetch_optional(a.state.db.pool())
            .await
            .unwrap();
    if let Some(text) = steering {
        return text;
    }
    sqlx::query_scalar(
        "SELECT content FROM messages WHERE message_id = ?1 OR message_id LIKE '%:' || ?1
         UNION ALL SELECT CAST(prepared_payload AS TEXT) FROM durable_turns
           WHERE origin_subscription_event_id = ?1
         LIMIT 1",
    )
    .bind(admission_id)
    .fetch_one(a.state.db.pool())
    .await
    .unwrap()
}

/// Distinct notifications that reached the Coordinator, asserting none reached it twice.
async fn subscription_deliveries(a: &TestInstance) -> usize {
    let mut ids: Vec<String> = sqlx::query_scalar(
        "SELECT origin_subscription_event_id FROM durable_turns WHERE origin_kind = 'subscription_event'
         UNION ALL SELECT message_id FROM steering_messages WHERE origin_kind = 'subscription_event'
         UNION ALL SELECT message_id FROM messages WHERE message_id LIKE 'federation:%'
           AND message_id NOT IN (SELECT origin_subscription_event_id FROM durable_turns
                                  WHERE origin_subscription_event_id IS NOT NULL)",
    )
    .fetch_all(a.state.db.pool())
    .await
    .unwrap();
    let total = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(
        ids.len(),
        total,
        "a notification reached the Coordinator twice: {ids:?}"
    );
    total
}

fn assert_wait_text(text: &str, kind: &str, occurrence: &str, transcript: &str) {
    assert!(
        text.contains("This is a wait, not execution completion"),
        "{text}"
    );
    assert!(
        text.contains("asserted by the authenticated peer"),
        "{text}"
    );
    assert!(!text.contains("terminal execution facts"), "{text}");
    assert!(text.contains(kind), "{text}");
    assert!(text.contains(occurrence), "{text}");
    assert!(text.contains(transcript), "{text}");
    for peer_text in [
        "PEER-AUTHORED-TITLE",
        "PEER-AUTHORED-PLAN",
        "PEER-AUTHORED-QUESTION",
    ] {
        assert!(
            !text.contains(peer_text),
            "peer-authored text crossed: {text}"
        );
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn task_wait_question_wait_and_completion_reach_coordinator_once_in_order_across_continuation(
) {
    let a = TestInstance::start().await;
    let b = TestInstance::start().await;
    let peer = a.connect_to(&b).await;
    let source = source(&b).await;
    let remote = watch(&a, &peer, &source.product_conversation_id).await;
    assert_eq!(remote.event_profile, EventProfile::TerminalAndWaitsV2);
    let coordinator = a
        .state
        .db
        .coordinator_conversation_id()
        .await
        .unwrap()
        .unwrap();

    set_state(&b, &source.id, &task_wait()).await;
    sync(&a, &remote).await.unwrap();
    let row = refreshed(&a, &remote).await;
    assert_eq!(row.admitted_cursor.get(), 1);
    super::super::materialize_received(&a, &coordinator).await;

    let successor = continue_member(&b, &source.id).await;
    let authority = QuestionRequestAuthority::new();
    let request_id = authority.request_id().unwrap().to_string();
    set_state(&b, &successor.id, &question_wait(authority)).await;
    sync(&a, &row).await.unwrap();
    let row = refreshed(&a, &row).await;
    assert_eq!(row.admitted_cursor.get(), 2);

    set_state(&b, &successor.id, &ConvState::Idle).await;
    commit_terminal(&b, &successor, TerminalFactOutcome::Completed).await;
    sync(&a, &row).await.unwrap();
    let row = refreshed(&a, &row).await;
    assert_eq!(row.admitted_cursor.get(), 3);
    // Further passes acknowledge and must not re-deliver anything.
    sync(&a, &row).await.unwrap();
    sync(&a, &row).await.unwrap();
    assert_eq!(refreshed(&a, &row).await.admitted_cursor.get(), 3);
    assert_eq!(subscription_deliveries(&a).await, 3);

    let history = a
        .state
        .db
        .remote_notification_history(&row, SubscriptionCursor::START)
        .await
        .unwrap();
    assert_eq!(history.len(), 3);
    let facts: Vec<_> = history
        .iter()
        .map(|notification| {
            assert!(matches!(
                notification.disposition,
                RemoteNotificationDisposition::Accepted { .. }
            ));
            let SubscriptionEventDelivery::Fact { fact } = &notification.content else {
                panic!("fact delivery required")
            };
            fact.clone()
        })
        .collect();
    assert_eq!(
        facts
            .iter()
            .map(|fact| fact.sequence.get())
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
    let SubscriptionEventBody::TaskApprovalWait {
        occurrence_id: task_occurrence,
    } = &facts[0].body
    else {
        panic!("task approval wait first: {:?}", facts[0])
    };
    assert!(Uuid::parse_str(task_occurrence).is_ok());
    assert_eq!(facts[0].source_transcript_id.as_str(), source.id);
    assert_eq!(
        facts[1].body,
        SubscriptionEventBody::QuestionWait {
            occurrence_id: request_id.clone()
        }
    );
    assert_eq!(facts[1].source_transcript_id.as_str(), successor.id);
    assert!(matches!(
        facts[2].body,
        SubscriptionEventBody::Terminal {
            outcome: TerminalFactOutcome::Completed,
            ..
        }
    ));
    assert_eq!(facts[2].source_transcript_id.as_str(), successor.id);

    assert_wait_text(
        &coordinator_text(&a, &history[0].admission_id).await,
        "task_approval_wait",
        task_occurrence,
        &source.id,
    );
    assert_wait_text(
        &coordinator_text(&a, &history[1].admission_id).await,
        "question_wait",
        &request_id,
        &successor.id,
    );
    let completion = coordinator_text(&a, &history[2].admission_id).await;
    assert!(
        completion.contains("terminal execution facts"),
        "{completion}"
    );
    assert!(!completion.contains("This is a wait"), "{completion}");
    assert!(completion.contains("completed"), "{completion}");
    a.stop().await;
    b.stop().await;
}
