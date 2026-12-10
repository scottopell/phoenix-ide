//! Two-instance end-to-end coverage of a remote Coordinator answering a
//! question a watched conversation reported: handed-over gating, current versus
//! stale request, replay, and routing failures.

use super::task_proposals::{context, conversation, coordinator_transcript, parsed, tool};
use super::*;
use phoenix_core::domain::db_schema::InputOrigin;
use phoenix_core::domain::sm_state::{ConvState, QuestionRequestAuthority, UserQuestion};
use serde_json::json;

const QUESTION: &str = "Which database?";

fn question_wait(authority: QuestionRequestAuthority) -> ConvState {
    ConvState::AwaitingUserResponse {
        ask_message_id: None,
        tool_use_id: "question-tool".into(),
        request_authority: authority,
        questions: vec![UserQuestion {
            question: QUESTION.into(),
            header: "DB".into(),
            options: vec![],
            multi_select: false,
        }],
    }
}

async fn waiting(instance: &TestInstance, transcript: &str, authority: QuestionRequestAuthority) {
    instance
        .state
        .db
        .update_conversation_state(transcript, &question_wait(authority))
        .await
        .unwrap();
}

async fn watch(
    a: &TestInstance,
    peer: &phoenix_db::FederationPeerConnection,
    product: &phoenix_core::domain::product_conversation::ProductConversationId,
) {
    crate::api::federation::subscriptions::create_saved_peer_subscription(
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
    .unwrap();
}

async fn answer(
    a: &TestInstance,
    coordinator: &str,
    call: &str,
    peer: &str,
    transcript: &str,
    request_id: &str,
    text: &str,
) -> phoenix_tools::ToolOutput {
    tool(a, "answer_conversation_question")
        .run(
            json!({
                "instance": peer,
                "transcript_id": transcript,
                "request_id": request_id,
                "answers": {QUESTION: text},
            }),
            context(coordinator, call),
        )
        .await
}

fn still_waiting(state: &ConvState) -> bool {
    matches!(state, ConvState::AwaitingUserResponse { .. })
}

#[tokio::test]
async fn remote_coordinator_answers_a_reported_question_once_and_only_the_current_one() {
    let a = TestInstance::start().await;
    let b = TestInstance::start().await;
    let peer = a.connect_to(&b).await;
    let a_id = a.state.db.instance_id().await.unwrap();
    let b_id = b.state.db.instance_id().await.unwrap().to_string();
    let coordinator = coordinator_transcript(&a).await;
    let product = conversation(&b, "ask-target").await;
    watch(&a, &peer, &product).await;

    let first = QuestionRequestAuthority::new();
    let first_id = first.request_id().unwrap().to_string();
    waiting(&b, "ask-target", first).await;

    let output = answer(
        &a,
        &coordinator,
        "call-1",
        &b_id,
        "ask-target",
        &first_id,
        "SQLite",
    )
    .await;
    assert!(output.is_success(), "{}", output.output());
    assert_eq!(parsed(&output)["outcome"], "answered");
    let state = b
        .state
        .db
        .get_conversation("ask-target")
        .await
        .unwrap()
        .state;
    assert!(!still_waiting(&state));
    let messages = b.state.db.get_messages("ask-target").await.unwrap();
    let answered = messages
        .iter()
        .find(|message| message.message_id.starts_with("question-answer:"))
        .expect("answer persisted under the call-derived id");
    assert!(matches!(
        &answered.origin,
        InputOrigin::RemoteCoordinator { instance_id, .. } if *instance_id == a_id
    ));

    // The exact call again replays; nothing is redone.
    let before = b.state.db.get_messages("ask-target").await.unwrap().len();
    let output = answer(
        &a,
        &coordinator,
        "call-1",
        &b_id,
        "ask-target",
        &first_id,
        "SQLite",
    )
    .await;
    assert_eq!(
        parsed(&output)["outcome"],
        "replayed",
        "{}",
        output.output()
    );
    assert_eq!(
        b.state.db.get_messages("ask-target").await.unwrap().len(),
        before
    );
}

#[tokio::test]
async fn a_stale_request_a_mismatched_answer_and_an_unreported_question_change_nothing() {
    let a = TestInstance::start().await;
    let b = TestInstance::start().await;
    let peer = a.connect_to(&b).await;
    let b_id = b.state.db.instance_id().await.unwrap().to_string();
    let coordinator = coordinator_transcript(&a).await;
    let product = conversation(&b, "watched").await;
    watch(&a, &peer, &product).await;
    conversation(&b, "unwatched").await;

    let older = QuestionRequestAuthority::new();
    let older_id = older.request_id().unwrap().to_string();
    waiting(&b, "watched", older).await;
    let current = QuestionRequestAuthority::new();
    let current_id = current.request_id().unwrap().to_string();
    b.state
        .db
        .update_conversation_state("watched", &ConvState::Idle)
        .await
        .unwrap();
    waiting(&b, "watched", current).await;

    let stale = parsed(&answer(&a, &coordinator, "call-1", &b_id, "watched", &older_id, "x").await);
    assert_eq!(stale["outcome"], "stale_request");
    assert_eq!(stale["current_request_id"], current_id);

    let output = tool(&a, "answer_conversation_question")
        .run(
            json!({
                "instance": b_id,
                "transcript_id": "watched",
                "request_id": current_id,
                "answers": {"Some other question?": "x"},
            }),
            context(&coordinator, "call-2"),
        )
        .await;
    assert_eq!(parsed(&output)["outcome"], "answers_mismatch");
    assert!(still_waiting(
        &b.state.db.get_conversation("watched").await.unwrap().state
    ));

    // A question the destination never reported to this caller is the user's.
    let unreported = QuestionRequestAuthority::new();
    let unreported_id = unreported.request_id().unwrap().to_string();
    waiting(&b, "unwatched", unreported).await;
    let output = answer(
        &a,
        &coordinator,
        "call-3",
        &b_id,
        "unwatched",
        &unreported_id,
        "x",
    )
    .await;
    assert_eq!(parsed(&output)["outcome"], "not_handed_over");
    assert!(still_waiting(
        &b.state
            .db
            .get_conversation("unwatched")
            .await
            .unwrap()
            .state
    ));

    // Answering a request identity the destination never issued is not handed over either.
    let output = answer(
        &a,
        &coordinator,
        "call-4",
        &b_id,
        "watched",
        "invented",
        "x",
    )
    .await;
    assert_eq!(parsed(&output)["outcome"], "not_handed_over");
}

#[tokio::test]
async fn revoked_older_and_unknown_peers_never_answer_or_fall_back() {
    let a = TestInstance::start().await;
    let b = TestInstance::start().await;
    let peer = a.connect_to(&b).await;
    let b_id = b.state.db.instance_id().await.unwrap().to_string();
    let coordinator = coordinator_transcript(&a).await;
    let product = conversation(&b, "revoked-ask").await;
    watch(&a, &peer, &product).await;
    let authority = QuestionRequestAuthority::new();
    let request_id = authority.request_id().unwrap().to_string();
    waiting(&b, "revoked-ask", authority).await;
    // The same transcript and request on the caller's own instance must stay untouched.
    let local = conversation(&a, "revoked-ask").await;
    drop(local);
    waiting(&a, "revoked-ask", QuestionRequestAuthority::new()).await;

    for selector in ["missing-peer", "local-is-not-a-peer"] {
        let output = answer(
            &a,
            &coordinator,
            "call",
            selector,
            "revoked-ask",
            &request_id,
            "x",
        )
        .await;
        assert!(!output.is_success(), "{selector}: {}", output.output());
    }
    assert!(still_waiting(
        &a.state
            .db
            .get_conversation("revoked-ask")
            .await
            .unwrap()
            .state
    ));

    b.state
        .db
        .revoke_federation_enrollment(a.state.db.instance_id().await.unwrap())
        .await
        .unwrap();
    let output = answer(
        &a,
        &coordinator,
        "call",
        &b_id,
        "revoked-ask",
        &request_id,
        "x",
    )
    .await;
    assert!(!output.is_success(), "{}", output.output());
    assert!(still_waiting(
        &b.state
            .db
            .get_conversation("revoked-ask")
            .await
            .unwrap()
            .state
    ));

    let older = TestInstance::start_with_router(true, |_state| axum::Router::new()).await;
    a.connect_to(&older).await;
    let older_id = older.state.db.instance_id().await.unwrap().to_string();
    let output = answer(
        &a,
        &coordinator,
        "call",
        &older_id,
        "revoked-ask",
        &request_id,
        "x",
    )
    .await;
    assert!(!output.is_success());
    assert!(
        output.output().contains("peer_lacks_capability"),
        "{}",
        output.output()
    );
    assert!(still_waiting(
        &a.state
            .db
            .get_conversation("revoked-ask")
            .await
            .unwrap()
            .state
    ));
    older.stop().await;
    b.stop().await;
    a.stop().await;
}
