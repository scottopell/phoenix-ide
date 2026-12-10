use super::*;
use phoenix_core::domain::sm_state::QuestionRequestAuthority;

fn ask_content() -> MessageContent {
    MessageContent::agent(vec![ContentBlock::ToolUse {
        id: "reused".into(),
        name: "ask_user_question".into(),
        input: serde_json::json!({}),
    }])
}

fn request(id: &str) -> QuestionRequestAuthority {
    serde_json::from_value(serde_json::json!(id)).unwrap()
}

fn waiting(ask: Option<&str>) -> ConvState {
    ConvState::AwaitingUserResponse {
        questions: vec![],
        tool_use_id: "reused".into(),
        ask_message_id: ask.map(Into::into),
        request_authority: request("request"),
    }
}

async fn waiting_on(asks: &[&str]) -> (Database, String) {
    let db = Database::open_in_memory().await.unwrap();
    let conversation = db
        .create_conversation("c", "c", "/tmp", true, None, None)
        .await
        .unwrap();
    for ask in asks {
        db.add_message(ask, &conversation.id, &ask_content(), None, None)
            .await
            .unwrap();
    }
    db.update_conversation_state(&conversation.id, &waiting(asks.last().copied()))
        .await
        .unwrap();
    (db, conversation.id)
}

#[derive(Clone, Copy, Debug)]
enum Reply {
    User,
    Coordinator,
    Dismissal,
}

const REPLIES: [Reply; 3] = [Reply::User, Reply::Coordinator, Reply::Dismissal];

fn settlement(
    conversation_id: &str,
    ask: Option<&str>,
    reply: Reply,
    id: &str,
    sequence_id: i64,
) -> QuestionSettlementInput {
    let (content, origin, outcome, state) = match reply {
        Reply::User => (
            MessageContent::user("answer"),
            InputOrigin::UserApi,
            QuestionOutcome::Answered,
            ConvState::LlmRequesting { attempt: 1 },
        ),
        Reply::Coordinator => (
            MessageContent::user("answer"),
            InputOrigin::InternalConversation {
                product_conversation_id:
                    phoenix_core::domain::product_conversation::ProductConversationId::parse(
                        "coordinator",
                    )
                    .unwrap(),
                transcript_id: "coordinator-transcript".into(),
                source_call: None,
            },
            QuestionOutcome::Answered,
            ConvState::LlmRequesting { attempt: 1 },
        ),
        Reply::Dismissal => (
            MessageContent::system("[ask-user-question-dismissed]"),
            InputOrigin::SystemGenerated,
            QuestionOutcome::Dismissed,
            ConvState::Idle,
        ),
    };
    QuestionSettlementInput {
        message: Message {
            message_id: id.into(),
            conversation_id: conversation_id.into(),
            sequence_id,
            message_type: content.message_type(),
            content,
            origin,
            display_data: None,
            usage_data: None,
            created_at: phoenix_time::utc_now(),
        },
        ask: AskReference {
            message_id: ask.map(Into::into),
            tool_use_id: "reused".into(),
            request_authority: request("request"),
        },
        outcome,
        replay_update: matches!(reply, Reply::Dismissal).then_some(ProviderReplayUpdate::Clear),
        state,
        state_updated_at: phoenix_time::utc_now(),
        terminal: None,
    }
}

async fn wait_for(db: &Database, id: &str, ask: Option<&str>) {
    db.update_conversation_state(id, &waiting(ask))
        .await
        .unwrap();
}

async fn commit(db: &Database, input: &QuestionSettlementInput) {
    assert_eq!(
        db.settle_question(input).await,
        LocalAuthorityResult::DurableFactEstablished(QuestionSettlementOutcome::Committed)
    );
}

async fn refused(db: &Database, input: &QuestionSettlementInput) {
    assert_eq!(
        db.settle_question(input).await,
        LocalAuthorityResult::DurableFactEstablished(QuestionSettlementOutcome::NotWaiting)
    );
}

async fn not_committed(db: &Database, input: &QuestionSettlementInput) {
    assert!(matches!(
        db.settle_question(input).await,
        LocalAuthorityResult::DurableFactEstablished(QuestionSettlementOutcome::NotCommitted(_))
    ));
}

async fn count(db: &Database, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(db.pool()).await.unwrap()
}

#[tokio::test]
async fn each_reply_commits_message_resolution_and_state() {
    for reply in REPLIES {
        let (db, id) = waiting_on(&["ask"]).await;
        let input = settlement(&id, Some("ask"), reply, "reply", 10);
        commit(&db, &input).await;
        assert_eq!(db.get_conversation(&id).await.unwrap().state, input.state);
        let found = db
            .question_resolutions(&["reply", "unrelated"])
            .await
            .unwrap();
        assert_eq!(
            found["reply"],
            QuestionResolution {
                ask_message_id: "ask".into(),
                outcome: input.outcome,
            }
        );
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM steering_execution_occurrences WHERE source_kind = 'interaction_response' AND message_id = 'reply'").await,
            i64::from(matches!(reply, Reply::User)),
            "{reply:?}"
        );
    }
}

#[tokio::test]
async fn a_failure_at_any_write_commits_nothing() {
    for reply in REPLIES {
        for trigger in [
            "CREATE TRIGGER cut BEFORE INSERT ON question_resolutions BEGIN SELECT RAISE(ABORT, 'cut'); END",
            "CREATE TRIGGER cut BEFORE UPDATE OF state ON conversations BEGIN SELECT RAISE(ABORT, 'cut'); END",
        ] {
            let (db, id) = waiting_on(&["ask"]).await;
            sqlx::query(trigger).execute(db.pool()).await.unwrap();
            let input = settlement(&id, Some("ask"), reply, "reply", 10);
            not_committed(&db, &input).await;
            assert_eq!(count(&db, "SELECT COUNT(*) FROM messages").await, 1, "{reply:?} {trigger}");
            assert_eq!(count(&db, "SELECT COUNT(*) FROM question_resolutions").await, 0);
            assert_eq!(count(&db, "SELECT COUNT(*) FROM steering_execution_occurrences").await, 0);
            assert!(matches!(
                db.get_conversation(&id).await.unwrap().state,
                ConvState::AwaitingUserResponse { .. }
            ));
            sqlx::query("DROP TRIGGER cut").execute(db.pool()).await.unwrap();
            commit(&db, &input).await;
            assert_eq!(count(&db, "SELECT COUNT(*) FROM question_resolutions").await, 1);
        }
    }
}

#[tokio::test]
async fn a_wait_without_an_ask_identity_resolves_to_the_newest_matching_ask() {
    for reply in REPLIES {
        let (db, id) = waiting_on(&["superseded", "ask"]).await;
        wait_for(&db, &id, None).await;
        commit(&db, &settlement(&id, None, reply, "reply", 10)).await;
        let found = db.question_resolutions(&["reply"]).await.unwrap();
        assert_eq!(found["reply"].ask_message_id, "ask", "{reply:?}");
    }
}

#[tokio::test]
async fn pending_wait_without_an_ask_identity_is_identified_when_loaded() {
    let (db, id) = waiting_on(&["superseded", "ask"]).await;
    let mut state = waiting(None);
    db.identify_pending_ask(&id, &mut state).await.unwrap();
    assert!(
        matches!(state, ConvState::AwaitingUserResponse { ask_message_id: Some(ask), .. } if ask == "ask")
    );
}

#[tokio::test]
async fn an_older_matching_ask_is_not_what_a_wait_is_waiting_on() {
    let (db, id) = waiting_on(&["ask"]).await;
    db.add_message(
        "later",
        &id,
        &MessageContent::agent(vec![ContentBlock::text("later")]),
        None,
        None,
    )
    .await
    .unwrap();
    wait_for(&db, &id, None).await;
    commit(&db, &settlement(&id, None, Reply::User, "reply", 10)).await;
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM question_resolutions").await,
        0
    );
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM messages WHERE message_id = 'reply'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn repeated_tool_use_id_resolves_each_ask_to_its_own_reply() {
    let (db, id) = waiting_on(&["ask-1", "ask-2"]).await;
    for (ask, reply, message, sequence) in [
        ("ask-1", Reply::User, "reply-1", 10),
        ("ask-2", Reply::Dismissal, "reply-2", 11),
    ] {
        wait_for(&db, &id, Some(ask)).await;
        commit(&db, &settlement(&id, Some(ask), reply, message, sequence)).await;
    }
    let found = db
        .question_resolutions(&["reply-1", "reply-2"])
        .await
        .unwrap();
    assert_eq!(found["reply-1"].ask_message_id, "ask-1");
    assert_eq!(found["reply-2"].ask_message_id, "ask-2");
}

#[tokio::test]
async fn an_ask_of_another_conversation_is_refused() {
    let (db, _) = waiting_on(&["ask"]).await;
    let other = db
        .create_conversation("other", "other", "/tmp", true, None, None)
        .await
        .unwrap();
    wait_for(&db, &other.id, Some("ask")).await;
    not_committed(
        &db,
        &settlement(&other.id, Some("ask"), Reply::User, "reply", 10),
    )
    .await;
    assert_eq!(count(&db, "SELECT COUNT(*) FROM messages").await, 1);
}

#[tokio::test]
async fn a_second_reply_after_the_first_committed_changes_nothing() {
    for (first, second) in [
        (Reply::User, Reply::Dismissal),
        (Reply::Dismissal, Reply::User),
    ] {
        let (db, id) = waiting_on(&["ask"]).await;
        let input = settlement(&id, Some("ask"), first, "first", 10);
        commit(&db, &input).await;
        refused(&db, &settlement(&id, Some("ask"), second, "second", 11)).await;
        assert_eq!(db.get_conversation(&id).await.unwrap().state, input.state);
        let found = db.question_resolutions(&["first", "second"]).await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found["first"].outcome, input.outcome);
    }
}

#[tokio::test]
async fn a_reply_to_another_ask_or_request_is_refused() {
    let (db, id) = waiting_on(&["ask-1", "ask-2"]).await;
    let input = settlement(&id, Some("ask-2"), Reply::User, "reply", 10);
    let mut other_ask = input.clone();
    other_ask.ask.message_id = Some("ask-1".into());
    let mut other_request = input.clone();
    other_request.ask.request_authority = request("another");
    let mut other_tool = input.clone();
    other_tool.ask.tool_use_id = "another".into();
    for stale in [other_ask, other_request, other_tool] {
        refused(&db, &stale).await;
    }
    assert_eq!(count(&db, "SELECT COUNT(*) FROM messages").await, 2);
    commit(&db, &input).await;
}

#[tokio::test]
async fn a_row_left_by_the_pre_atomic_crash_window_is_replaced_while_the_wait_persists() {
    let (db, id) = waiting_on(&["ask"]).await;
    commit(
        &db,
        &settlement(&id, Some("ask"), Reply::Coordinator, "lost", 10),
    )
    .await;
    wait_for(&db, &id, Some("ask")).await;
    commit(&db, &settlement(&id, Some("ask"), Reply::User, "kept", 11)).await;
    let found = db.question_resolutions(&["lost", "kept"]).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found["kept"].ask_message_id, "ask");
}

#[tokio::test]
async fn a_command_that_errs_after_committing_is_classified_committed() {
    for reply in REPLIES {
        for ask in [Some("ask"), None] {
            let (db, id) = waiting_on(&["ask"]).await;
            let input = settlement(&id, ask, reply, "reply", 10);
            commit(&db, &input).await;
            assert_eq!(
                db.classify_settlement(&input, "injected").await,
                LocalAuthorityResult::DurableFactEstablished(QuestionSettlementOutcome::Committed)
            );
        }
    }
}

#[tokio::test]
async fn a_message_with_the_settling_identity_is_not_proof_of_the_settlement() {
    let (db, id) = waiting_on(&["ask"]).await;
    let input = settlement(&id, Some("ask"), Reply::User, "reply", 10);
    db.add_message("reply", &id, &MessageContent::user("unrelated"), None, None)
        .await
        .unwrap();
    assert_eq!(
        db.settle_question(&input).await,
        LocalAuthorityResult::DurableFactUnclassified
    );
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM question_resolutions").await,
        0
    );
}

#[tokio::test]
async fn an_unavailable_classification_read_is_unclassified() {
    let (db, id) = waiting_on(&["ask"]).await;
    let input = settlement(&id, Some("ask"), Reply::User, "reply", 10);
    db.pool().close().await;
    assert_eq!(
        db.settle_question(&input).await,
        LocalAuthorityResult::DurableFactUnclassified
    );
}

#[tokio::test]
async fn undecodable_content_identifies_no_ask_and_blocks_no_reply() {
    for reply in REPLIES {
        let (db, id) = waiting_on(&["ask"]).await;
        wait_for(&db, &id, None).await;
        sqlx::query("UPDATE messages SET content = '[{\"type\":\"future_block\"}]'")
            .execute(db.pool())
            .await
            .unwrap();
        let mut state = waiting(None);
        db.identify_pending_ask(&id, &mut state).await.unwrap();
        assert_eq!(state, waiting(None));

        let input = settlement(&id, None, reply, "reply", 10);
        commit(&db, &input).await;
        assert_eq!(db.get_conversation(&id).await.unwrap().state, input.state);
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM question_resolutions").await,
            0
        );
        assert_eq!(
            db.classify_settlement(&input, "injected").await,
            LocalAuthorityResult::DurableFactEstablished(QuestionSettlementOutcome::Committed)
        );
    }
}

#[tokio::test]
async fn deleting_a_conversation_removes_answered_and_dismissed_asks() {
    let (db, id) = waiting_on(&["ask-1", "ask-2"]).await;
    for (ask, reply, message, sequence) in [
        ("ask-1", Reply::User, "reply-1", 10),
        ("ask-2", Reply::Dismissal, "reply-2", 11),
    ] {
        wait_for(&db, &id, Some(ask)).await;
        commit(&db, &settlement(&id, Some(ask), reply, message, sequence)).await;
    }
    db.delete_conversation(&id).await.unwrap();
    assert_eq!(count(&db, "SELECT COUNT(*) FROM messages").await, 0);
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM question_resolutions").await,
        0
    );
}
