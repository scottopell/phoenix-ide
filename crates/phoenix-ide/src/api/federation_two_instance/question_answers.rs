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

    let answer_input = json!({
        "instance": b_id,
        "transcript_id": "ask-target",
        "request_id": first_id,
        "answers": {QUESTION: "SQLite"},
        "notes": {QUESTION: "after CI"},
    });
    let output = tool(&a, "answer_conversation_question")
        .run(answer_input.clone(), context(&coordinator, "call-1"))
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
        InputOrigin::RemoteCoordinator { instance_id, transcript_id, source_call: Some(call), .. }
            if *instance_id == a_id && transcript_id == &coordinator
                && call.message_id == "coordinator-assistant" && call.tool_use_id == "call-1"
    ));
    assert_eq!(
        answered.content,
        phoenix_core::domain::db_schema::MessageContent::user(concat!(
            "The Coordinator answered your questions for the user:\n",
            "Agent question (DB): \"Which database?\"\n",
            "Coordinator-written answer: \"SQLite\"\n",
            "Coordinator-written note: after CI",
        ))
    );

    // The exact call again replays; nothing is redone.
    let before = b.state.db.get_messages("ask-target").await.unwrap().len();
    let output = tool(&a, "answer_conversation_question")
        .run(answer_input, context(&coordinator, "call-1"))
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

async fn answer_text(
    a: &TestInstance,
    coordinator: &str,
    call: &str,
    peer: &str,
    transcript: &str,
    request_id: &str,
    text: &str,
) -> serde_json::Value {
    parsed(&answer(a, coordinator, call, peer, transcript, request_id, text).await)
}

#[tokio::test]
async fn a_reused_call_with_different_content_is_never_replayed() {
    let a = TestInstance::start().await;
    let b = TestInstance::start().await;
    let peer = a.connect_to(&b).await;
    let b_id = b.state.db.instance_id().await.unwrap().to_string();
    let coordinator = coordinator_transcript(&a).await;
    let product = conversation(&b, "bound-target").await;
    watch(&a, &peer, &product).await;
    let authority = QuestionRequestAuthority::new();
    let request_id = authority.request_id().unwrap().to_string();
    waiting(&b, "bound-target", authority).await;

    assert_eq!(
        answer_text(
            &a,
            &coordinator,
            "call-1",
            &b_id,
            "bound-target",
            &request_id,
            "SQLite"
        )
        .await["outcome"],
        "answered"
    );
    let messages = b.state.db.get_messages("bound-target").await.unwrap().len();
    // Another answer under the same call is not the same request.
    assert_eq!(
        answer_text(
            &a,
            &coordinator,
            "call-1",
            &b_id,
            "bound-target",
            &request_id,
            "Postgres"
        )
        .await["outcome"],
        "source_call_reused"
    );
    // Nor is a different question request.
    assert_eq!(
        answer_text(
            &a,
            &coordinator,
            "call-1",
            &b_id,
            "bound-target",
            "another-request",
            "SQLite"
        )
        .await["outcome"],
        "source_call_reused"
    );
    // Notes are part of the request.
    let with_notes = tool(&a, "answer_conversation_question")
        .run(
            json!({
                "instance": b_id,
                "transcript_id": "bound-target",
                "request_id": request_id,
                "answers": {QUESTION: "SQLite"},
                "notes": {QUESTION: "from the user"},
            }),
            context(&coordinator, "call-1"),
        )
        .await;
    assert_eq!(parsed(&with_notes)["outcome"], "source_call_reused");
    // The exact request still replays, and nothing was written by the others.
    assert_eq!(
        answer_text(
            &a,
            &coordinator,
            "call-1",
            &b_id,
            "bound-target",
            &request_id,
            "SQLite"
        )
        .await["outcome"],
        "replayed"
    );
    assert_eq!(
        b.state.db.get_messages("bound-target").await.unwrap().len(),
        messages
    );
}

#[tokio::test]
async fn a_completed_answer_replays_after_the_worker_moves_to_a_successor_transcript() {
    let a = TestInstance::start().await;
    let b = TestInstance::start().await;
    let peer = a.connect_to(&b).await;
    let b_id = b.state.db.instance_id().await.unwrap().to_string();
    let coordinator = coordinator_transcript(&a).await;
    let product = conversation(&b, "moving-target").await;
    watch(&a, &peer, &product).await;
    let authority = QuestionRequestAuthority::new();
    let request_id = authority.request_id().unwrap().to_string();
    waiting(&b, "moving-target", authority).await;
    assert_eq!(
        answer_text(
            &a,
            &coordinator,
            "call-1",
            &b_id,
            "moving-target",
            &request_id,
            "SQLite"
        )
        .await["outcome"],
        "answered"
    );
    // The answered conversation runs a turn; let it finish before forcing the state.
    for _ in 0..100 {
        if matches!(
            b.state
                .db
                .get_conversation("moving-target")
                .await
                .unwrap()
                .state,
            ConvState::Idle
        ) {
            break;
        }
        // test-timing-allow: poll the destination runtime actor, which persists its settled state asynchronously, under a liveness bound.
        phoenix_time::timer::sleep(std::time::Duration::from_millis(50)).await;
    }
    b.state
        .db
        .update_conversation_state(
            "moving-target",
            &ConvState::ContextExhausted {
                summary: "continue".into(),
            },
        )
        .await
        .unwrap();
    let crate::db::ContinueOutcome::Created(successor) = b
        .state
        .db
        .continue_conversation("moving-target")
        .await
        .unwrap()
    else {
        panic!("expected a successor transcript");
    };

    assert_eq!(
        answer_text(
            &a,
            &coordinator,
            "call-1",
            &b_id,
            "moving-target",
            &request_id,
            "SQLite"
        )
        .await["outcome"],
        "replayed",
        "the exact retry is answered from its own receipt"
    );
    let fresh = answer_text(
        &a,
        &coordinator,
        "call-2",
        &b_id,
        "moving-target",
        &request_id,
        "SQLite",
    )
    .await;
    assert_eq!(fresh["outcome"], "stale_transcript");
    assert_eq!(fresh["current_transcript_id"], successor.id);
}

#[tokio::test]
async fn overlapping_exact_retries_answer_once_and_replay() {
    let a = TestInstance::start().await;
    let b = TestInstance::start().await;
    let peer = a.connect_to(&b).await;
    let b_id = b.state.db.instance_id().await.unwrap().to_string();
    let coordinator = coordinator_transcript(&a).await;
    let product = conversation(&b, "racing-target").await;
    watch(&a, &peer, &product).await;
    let authority = QuestionRequestAuthority::new();
    let request_id = authority.request_id().unwrap().to_string();
    waiting(&b, "racing-target", authority).await;

    // Hold the destination's admission so both identical requests are in flight
    // before either settles the question.
    let admission = b
        .state
        .runtime
        .mutation_admission("racing-target")
        .await
        .unwrap();
    let held = admission.lock().await;
    let spawn_call = || {
        let tool = tool(&a, "answer_conversation_question");
        let input = json!({
            "instance": b_id,
            "transcript_id": "racing-target",
            "request_id": request_id,
            "answers": {QUESTION: "SQLite"},
        });
        let ctx = context(&coordinator, "call-1");
        tokio::spawn(async move { parsed(&tool.run(input, ctx).await) })
    };
    let first = spawn_call();
    let second = spawn_call();
    // test-timing-allow: both requests must be parked on the held admission before it is released; parking has no observable signal.
    phoenix_time::timer::sleep(std::time::Duration::from_millis(400)).await;
    drop(held);
    let mut outcomes = vec![
        first.await.unwrap()["outcome"].as_str().unwrap().to_owned(),
        second.await.unwrap()["outcome"]
            .as_str()
            .unwrap()
            .to_owned(),
    ];
    outcomes.sort();
    assert_eq!(outcomes, ["answered", "replayed"]);
    let answers = b
        .state
        .db
        .get_messages("racing-target")
        .await
        .unwrap()
        .iter()
        .filter(|message| message.message_id.starts_with("question-answer:"))
        .count();
    assert_eq!(answers, 1);
}
