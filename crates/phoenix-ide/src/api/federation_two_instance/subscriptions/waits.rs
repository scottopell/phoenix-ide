//! Two-instance end-to-end coverage of federated wait events (`terminal_and_waits_v2`).

use super::*;
use phoenix_core::domain::sm_state::{ConvState, QuestionRequestAuthority, UserQuestion};
use phoenix_db::federation_subscriptions::{RemoteNotificationDisposition, RemoteSubscription};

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

#[tokio::test]
async fn new_consumer_with_old_producer_falls_back_to_terminal_v1_and_never_probes_v2_again() {
    use axum::response::IntoResponse;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let v2_calls = Arc::new(AtomicUsize::new(0));
    let v2_installed = Arc::new(AtomicBool::new(false));
    let b = TestInstance::start_with_router(false, {
        let v2_calls = v2_calls.clone();
        let v2_installed = v2_installed.clone();
        move |state| {
            create_router(state).layer(axum::middleware::from_fn(
                move |request: axum::extract::Request, next: axum::middleware::Next| {
                    let v2_calls = v2_calls.clone();
                    let v2_installed = v2_installed.clone();
                    async move {
                        if request
                            .uri()
                            .path()
                            .starts_with("/api/federation/peer/subscriptions/v2/")
                        {
                            v2_calls.fetch_add(1, Ordering::SeqCst);
                            if !v2_installed.load(Ordering::SeqCst) {
                                return axum::http::StatusCode::NOT_FOUND.into_response();
                            }
                        }
                        next.run(request).await
                    }
                },
            ))
        }
    })
    .await;
    let a = TestInstance::start().await;
    let peer = a.connect_to(&b).await;
    let source = source(&b).await;
    let remote = watch(&a, &peer, &source.product_conversation_id).await;
    assert_eq!(remote.event_profile, EventProfile::TerminalV1);
    assert!(remote.enrolled);
    assert_eq!(v2_calls.load(Ordering::SeqCst), 1, "one v2 create probe");
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT event_profile FROM federation_subscriptions")
            .fetch_one(b.state.db.pool())
            .await
            .unwrap(),
        "terminal_v1"
    );

    set_state(&b, &source.id, &task_wait()).await;
    set_state(&b, &source.id, &ConvState::Idle).await;
    commit_terminal(&b, &source, TerminalFactOutcome::Completed).await;
    sync(&a, &remote).await.unwrap();
    sync(&a, &remote).await.unwrap();
    let row = refreshed(&a, &remote).await;
    assert_eq!(row.admitted_cursor.get(), 1);
    let history = a
        .state
        .db
        .remote_notification_history(&row, SubscriptionCursor::START)
        .await
        .unwrap();
    assert_eq!(history.len(), 1);
    assert!(matches!(
        &history[0].content,
        SubscriptionEventDelivery::Fact { fact } if matches!(
            fact.body,
            SubscriptionEventBody::Terminal { outcome: TerminalFactOutcome::Completed, .. }
        )
    ));
    assert_eq!(subscription_deliveries(&a).await, 1);
    assert_eq!(
        v2_calls.load(Ordering::SeqCst),
        1,
        "sync, replay and authorize stay on v1 after a downgrade"
    );

    // The producer upgrades: re-watching reuses the v1-bound identity through v1 create.
    v2_installed.store(true, Ordering::SeqCst);
    let again = watch(&a, &peer, &source.product_conversation_id).await;
    assert_eq!(again.subscription_id, remote.subscription_id);
    assert_eq!(again.event_profile, EventProfile::TerminalV1);
    assert_eq!(
        v2_calls.load(Ordering::SeqCst),
        1,
        "no v2 probe for a v1-bound identity"
    );
    a.stop().await;
    b.stop().await;
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn old_consumer_with_new_producer_sees_terminal_facts_only_in_unchanged_v1_shapes() {
    let a = TestInstance::start().await;
    let b = TestInstance::start().await;
    let peer = a.connect_to(&b).await;
    let caller = a.state.db.instance_id().await.unwrap();
    let destination = b.state.db.instance_id().await.unwrap();
    let source = source(&b).await;
    let create = create_request(
        caller,
        destination,
        source.product_conversation_id.clone(),
        Uuid::new_v4(),
    );
    let post = |path: &'static str, body: serde_json::Value| {
        let request = b
            .client
            .post(b.endpoint(path))
            .bearer_auth(peer.bearer_credential.expose())
            .json(&body);
        async move {
            let response = request.send().await.unwrap();
            assert!(response.status().is_success(), "{}", response.status());
            response.json::<serde_json::Value>().await.unwrap()
        }
    };
    let created = post(
        "/api/federation/peer/subscriptions/create",
        serde_json::to_value(&create).unwrap(),
    )
    .await;
    assert_eq!(created["result"]["kind"], "created");
    serde_json::from_value::<SubscriptionResponse>(created).unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT event_profile FROM federation_subscriptions")
            .fetch_one(b.state.db.pool())
            .await
            .unwrap(),
        "terminal_v1"
    );

    set_state(&b, &source.id, &task_wait()).await;
    set_state(
        &b,
        &source.id,
        &question_wait(QuestionRequestAuthority::new()),
    )
    .await;
    set_state(&b, &source.id, &ConvState::Idle).await;
    commit_terminal(&b, &source, TerminalFactOutcome::Completed).await;

    let mut replay = create.clone();
    replay.operation = SubscriptionOperation::Replay {
        after: SubscriptionCursor::START,
    };
    let replayed = post(
        "/api/federation/peer/subscriptions/replay",
        serde_json::to_value(&replay).unwrap(),
    )
    .await;
    assert_eq!(replayed["result"]["kind"], "replay");
    assert_eq!(replayed["result"]["replay"]["kind"], "facts");
    let events = replayed["result"]["replay"]["events"].as_array().unwrap();
    assert_eq!(
        events.len(),
        1,
        "waits never appear on terminal_v1: {replayed}"
    );
    let mut keys: Vec<_> = events[0].as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "event_id",
            "occurred_at_us",
            "occurrence",
            "outcome",
            "sequence",
            "source_transcript_id"
        ]
    );
    assert_eq!(events[0]["sequence"], 1);
    assert_eq!(events[0]["outcome"], "completed");
    let response: SubscriptionResponse = serde_json::from_value(replayed).unwrap();
    let SubscriptionResult::Replay {
        replay: SubscriptionReplay::Facts { events },
    } = response.result
    else {
        panic!("v1 facts required")
    };

    let mut authorize = create;
    authorize.operation = SubscriptionOperation::Authorize {
        delivery: SubscriptionDelivery::Fact {
            fact: events[0].clone(),
        },
    };
    let authorized = post(
        "/api/federation/peer/subscriptions/authorize",
        serde_json::to_value(&authorize).unwrap(),
    )
    .await;
    assert_eq!(authorized["result"]["kind"], "authorization");
    assert_eq!(authorized["result"]["authorization"]["kind"], "authorized");
    serde_json::from_value::<SubscriptionResponse>(authorized).unwrap();
    a.stop().await;
    b.stop().await;
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn invalid_v2_replay_stages_nothing_and_other_subscriptions_in_the_batch_still_sync() {
    let corrupt_product = Arc::new(std::sync::Mutex::new(None::<String>));
    let b = TestInstance::start_with_router(false, {
        let corrupt_product = corrupt_product.clone();
        move |state| {
            create_router(state).layer(axum::middleware::from_fn(
                move |request: axum::extract::Request, next: axum::middleware::Next| {
                    let corrupt_product = corrupt_product.clone();
                    async move {
                        let is_replay =
                            request.uri().path() == "/api/federation/peer/subscriptions/v2/replay";
                        let response = next.run(request).await;
                        let Some(product) = corrupt_product.lock().unwrap().clone() else {
                            return response;
                        };
                        if !is_replay {
                            return response;
                        }
                        let status = response.status();
                        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                            .await
                            .unwrap();
                        let mut value: serde_json::Value = serde_json::from_slice(&body).unwrap();
                        if value["reference"]["product_conversation_id"] == product.as_str() {
                            for event in value["result"]["replay"]["events"].as_array_mut().unwrap()
                            {
                                event["body"]["kind"] = "mystery_wait".into();
                            }
                        }
                        axum::response::Response::builder()
                            .status(status)
                            .header("content-type", "application/json")
                            .body(axum::body::Body::from(serde_json::to_vec(&value).unwrap()))
                            .unwrap()
                    }
                },
            ))
        }
    })
    .await;
    let a = TestInstance::start().await;
    let peer = a.connect_to(&b).await;
    let bad_source = source(&b).await;
    let good_source = b
        .state
        .db
        .create_conversation("remote-good-source", "good", "/tmp", true, None, None)
        .await
        .unwrap();
    let bad = watch(&a, &peer, &bad_source.product_conversation_id).await;
    let good = watch(&a, &peer, &good_source.product_conversation_id).await;
    set_state(&b, &bad_source.id, &task_wait()).await;
    set_state(&b, &good_source.id, &task_wait()).await;
    *corrupt_product.lock().unwrap() = Some(bad_source.product_conversation_id.to_string());

    let batch = a
        .state
        .db
        .next_remote_subscription_sync_batch(4)
        .await
        .unwrap();
    assert_eq!(batch.len(), 2);
    let mut outcomes = Vec::new();
    for remote in &batch {
        outcomes.push((remote.subscription_id, sync(&a, remote).await));
    }
    for (id, outcome) in &outcomes {
        if *id == bad.subscription_id {
            assert!(outcome.is_err(), "invalid peer data must be rejected");
        } else {
            assert_eq!(*id, good.subscription_id);
            outcome.as_ref().unwrap();
        }
    }

    let bad_row = refreshed(&a, &bad).await;
    assert_eq!(bad_row.state, SubscriptionState::Active);
    assert_eq!(bad_row.admitted_cursor, SubscriptionCursor::START);
    assert!(a
        .state
        .db
        .remote_notification_history(&bad_row, SubscriptionCursor::START)
        .await
        .unwrap()
        .is_empty());
    let good_row = refreshed(&a, &good).await;
    assert_eq!(good_row.admitted_cursor.get(), 1);
    assert_eq!(subscription_deliveries(&a).await, 1);

    // Once the peer sends valid data again, the rejected wait is delivered from the same cursor.
    *corrupt_product.lock().unwrap() = None;
    sync(&a, &bad_row).await.unwrap();
    assert_eq!(refreshed(&a, &bad).await.admitted_cursor.get(), 1);
    assert_eq!(subscription_deliveries(&a).await, 2);
    a.stop().await;
    b.stop().await;
}

#[tokio::test]
async fn unwatch_suppresses_a_pending_wait_and_401_still_settles_revocation() {
    let a = TestInstance::start().await;
    let b = TestInstance::start().await;
    let peer = a.connect_to(&b).await;
    let first = source(&b).await;
    let second = b
        .state
        .db
        .create_conversation("remote-second-source", "second", "/tmp", true, None, None)
        .await
        .unwrap();
    let unwatched = watch(&a, &peer, &first.product_conversation_id).await;
    let revoked = watch(&a, &peer, &second.product_conversation_id).await;

    set_state(&b, &first.id, &task_wait()).await;
    let pending = stage_one(&a, &b, &peer, &unwatched).await;
    assert!(matches!(
        &pending.content,
        SubscriptionEventDelivery::Fact { fact }
            if matches!(fact.body, SubscriptionEventBody::TaskApprovalWait { .. })
    ));
    let receipt = unsubscribe_remote(&a.state.db, &resolved(&peer), &unwatched)
        .await
        .unwrap();
    assert!(receipt.local_stopped && receipt.remote_confirmed);
    sync(&a, &unwatched).await.unwrap();
    let row = refreshed(&a, &unwatched).await;
    assert_eq!(row.state, SubscriptionState::Unsubscribed);
    let history = a
        .state
        .db
        .remote_notification_history(&row, SubscriptionCursor::START)
        .await
        .unwrap();
    assert_eq!(history.len(), 1);
    assert!(matches!(
        history[0].disposition,
        RemoteNotificationDisposition::Suppressed { .. }
    ));
    assert_eq!(subscription_deliveries(&a).await, 0);

    set_state(
        &b,
        &second.id,
        &question_wait(QuestionRequestAuthority::new()),
    )
    .await;
    b.state
        .db
        .revoke_federation_enrollment(a.state.db.instance_id().await.unwrap())
        .await
        .unwrap();
    sync(&a, &revoked).await.unwrap();
    let row = refreshed(&a, &revoked).await;
    assert_eq!(row.state, SubscriptionState::Revoked);
    assert_eq!(row.admitted_cursor, SubscriptionCursor::START);
    assert_eq!(subscription_deliveries(&a).await, 0);
    a.stop().await;
    b.stop().await;
}
