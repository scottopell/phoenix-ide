use super::*;
use phoenix_core::domain::sm_state::QuestionRequestAuthority;

fn ask_content() -> MessageContent {
    MessageContent::agent(vec![ContentBlock::ToolUse {
        id: "reused".into(),
        name: "ask_user_question".into(),
        input: serde_json::json!({}),
    }])
}

fn waiting(ask: Option<&str>) -> ConvState {
    ConvState::AwaitingUserResponse {
        questions: vec![],
        tool_use_id: "reused".into(),
        ask_message_id: ask.map(Into::into),
        request_authority: QuestionRequestAuthority::new(),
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
            created_at: Utc::now(),
        },
        ask: AskReference {
            message_id: ask.map(Into::into),
            tool_use_id: "reused".into(),
        },
        outcome,
        replay_update: matches!(reply, Reply::Dismissal).then_some(ProviderReplayUpdate::Clear),
        state,
        state_updated_at: Utc::now(),
        terminal: None,
    }
}

async fn count(db: &Database, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(db.pool()).await.unwrap()
}

#[tokio::test]
async fn each_reply_commits_message_resolution_and_state() {
    for reply in REPLIES {
        let (db, id) = waiting_on(&["ask"]).await;
        let input = settlement(&id, Some("ask"), reply, "reply", 10);
        db.settle_question(&input).await.unwrap();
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
            db.settle_question(&input).await.unwrap_err();
            assert_eq!(count(&db, "SELECT COUNT(*) FROM messages").await, 1, "{reply:?} {trigger}");
            assert_eq!(count(&db, "SELECT COUNT(*) FROM question_resolutions").await, 0);
            assert_eq!(count(&db, "SELECT COUNT(*) FROM steering_execution_occurrences").await, 0);
            assert!(matches!(
                db.get_conversation(&id).await.unwrap().state,
                ConvState::AwaitingUserResponse { .. }
            ));
            sqlx::query("DROP TRIGGER cut").execute(db.pool()).await.unwrap();
            db.settle_question(&input).await.unwrap();
            assert_eq!(count(&db, "SELECT COUNT(*) FROM question_resolutions").await, 1);
        }
    }
}

#[tokio::test]
async fn a_wait_without_an_ask_identity_resolves_to_the_newest_matching_ask() {
    for reply in REPLIES {
        let (db, id) = waiting_on(&["superseded", "ask"]).await;
        db.settle_question(&settlement(&id, None, reply, "reply", 10))
            .await
            .unwrap();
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
    db.settle_question(&settlement(&id, None, Reply::User, "reply", 10))
        .await
        .unwrap();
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
        db.settle_question(&settlement(&id, Some(ask), reply, message, sequence))
            .await
            .unwrap();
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
    db.settle_question(&settlement(
        &other.id,
        Some("ask"),
        Reply::User,
        "reply",
        10,
    ))
    .await
    .unwrap_err();
    assert_eq!(count(&db, "SELECT COUNT(*) FROM messages").await, 1);
}

#[tokio::test]
async fn deleting_a_conversation_removes_answered_and_dismissed_asks() {
    let (db, id) = waiting_on(&["ask-1", "ask-2"]).await;
    for (ask, reply, message, sequence) in [
        ("ask-1", Reply::User, "reply-1", 10),
        ("ask-2", Reply::Dismissal, "reply-2", 11),
    ] {
        db.settle_question(&settlement(&id, Some(ask), reply, message, sequence))
            .await
            .unwrap();
    }
    db.delete_conversation(&id).await.unwrap();
    assert_eq!(count(&db, "SELECT COUNT(*) FROM messages").await, 0);
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM question_resolutions").await,
        0
    );
}
