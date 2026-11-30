use crate::migrations::run_through_for_test;
use crate::Database;
use serde_json::{json, Value};

struct Transcript {
    db: Database,
    conversation_id: String,
    sequence: i64,
    _directory: tempfile::TempDir,
}

impl Transcript {
    async fn at_193() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("asks.db");
        let db = Database::open_prefix_for_test(path.to_str().unwrap(), 193)
            .await
            .unwrap();
        let conversation = db
            .create_conversation("asks", "asks", "/tmp", true, None, None)
            .await
            .unwrap();
        Self {
            db,
            conversation_id: conversation.id,
            sequence: 0,
            _directory: directory,
        }
    }

    async fn push(&mut self, id: &str, kind: &str, content: Value, origin: &str) {
        self.sequence += 1;
        sqlx::query(
                "INSERT INTO messages (message_id, conversation_id, sequence_id, message_type, content, created_at, origin_kind, origin_product_conversation_id, origin_transcript_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, '2026-01-01T00:00:00Z', ?6,
                     CASE ?6 WHEN 'internal_conversation' THEN 'coordinator' END,
                     CASE ?6 WHEN 'internal_conversation' THEN 'coordinator-transcript' END)",
            )
            .bind(id)
            .bind(&self.conversation_id)
            .bind(self.sequence)
            .bind(kind)
            .bind(content.to_string())
            .bind(origin)
            .execute(self.db.pool())
            .await
            .unwrap();
    }

    async fn ask(&mut self, id: &str, is_error: bool) {
        self.push(
            id,
            "agent",
            json!([{"type": "tool_use", "id": "reused", "name": "ask_user_question", "input": {}}]),
            "system_generated",
        )
        .await;
        let result = json!({"tool_use_id": "reused", "content": if is_error { "invalid" } else { super::ACCEPTED_RESULT }, "is_error": is_error});
        self.push(&format!("{id}-result"), "tool", result, "system_generated")
            .await;
    }

    async fn user(&mut self, id: &str, text: &str) {
        self.push(id, "user", json!({"text": text}), "user_api")
            .await;
    }

    async fn system(&mut self, id: &str, text: &str) {
        self.push(id, "system", json!({"text": text}), "system_generated")
            .await;
    }

    async fn set_state(&self, state: &Value) {
        sqlx::query("UPDATE conversations SET state = ?1, state_kind = ?3 WHERE id = ?2")
            .bind(state.to_string())
            .bind(&self.conversation_id)
            .bind(state["type"].as_str())
            .execute(self.db.pool())
            .await
            .unwrap();
    }

    async fn state(&self) -> Value {
        let state: String = sqlx::query_scalar("SELECT state FROM conversations WHERE id = ?1")
            .bind(&self.conversation_id)
            .fetch_one(self.db.pool())
            .await
            .unwrap();
        serde_json::from_str(&state).unwrap()
    }

    async fn migrate(&self) -> Vec<(String, String, String)> {
        assert_eq!(run_through_for_test(self.db.pool(), 194).await.unwrap(), 1);
        sqlx::query_as(
            "SELECT ask_message_id, outcome, resolution_message_id
                 FROM question_resolutions ORDER BY ask_message_id",
        )
        .fetch_all(self.db.pool())
        .await
        .unwrap()
    }
}

fn row(ask: &str, outcome: &str, by: &str) -> (String, String, String) {
    (ask.into(), outcome.into(), by.into())
}

#[test]
fn marker_matches_the_one_dismissal_writes() {
    let transition = include_str!("../../../../phoenix-state-machine/src/transition.rs");
    assert!(transition.contains(&format!(
        "USER_QUESTION_DISMISSED_MARKER: &str = \"{}\"",
        super::DISMISSED_MARKER
    )));
    for text in super::ANSWER_PREFIXES
        .iter()
        .chain([&super::ACCEPTED_RESULT])
    {
        assert!(transition.contains(text.trim_end()), "{text}");
    }
}

#[tokio::test]
async fn backfills_answers_dismissals_and_both_historical_declines() {
    let mut t = Transcript::at_193().await;
    t.ask("a", false).await;
    t.system("a-restart", "server restarted").await;
    t.user("a-reply", "Here are my answers:\nyes").await;
    t.ask("b", false).await;
    t.system("b-marker", super::DISMISSED_MARKER).await;
    t.user("b-later", "Here are my answers:\nno").await;
    t.ask("c", false).await;
    t.user(
        "c-reply",
        "The Coordinator answered your questions for the user:\nyes",
    )
    .await;
    t.ask("d", false).await;
    t.system("d-decline", super::SYSTEM_DECLINE).await;
    t.user("d-prompt", "Now do something else").await;
    t.ask("e", false).await;
    t.user("e-decline", super::USER_DECLINE).await;
    t.user("e-prompt", "Here are my answers:\nignored").await;
    assert_eq!(
        t.migrate().await,
        [
            row("a", "answered", "a-reply"),
            row("b", "dismissed", "b-marker"),
            row("c", "answered", "c-reply"),
            row("d", "dismissed", "d-decline"),
            row("e", "dismissed", "e-decline"),
        ]
    );
}

#[tokio::test]
async fn leaves_unresolved_and_rejected_asks_without_a_row() {
    let mut t = Transcript::at_193().await;
    t.ask("other-input", false).await;
    t.user("prompt", "Never mind").await;
    t.user("late-answer", "Here are my answers:\nyes").await;
    t.ask("skill", false).await;
    t.push(
        "skill-input",
        "skill",
        json!({"name": "s", "body": "b", "trigger": "/s"}),
        "user_api",
    )
    .await;
    t.user("after-skill", "Here are my answers:\nyes").await;
    t.ask("malformed", true).await;
    t.user("after-malformed", "Here are my answers:\nyes").await;
    t.ask("superseded", false).await;
    t.ask("open", false).await;
    assert!(t.migrate().await.is_empty());
}

#[tokio::test]
async fn ignores_an_ask_rejected_beside_another_call() {
    let mut t = Transcript::at_193().await;
    t.push(
        "shared",
        "agent",
        json!([
            {"type": "tool_use", "id": "reused", "name": "ask_user_question", "input": {}},
            {"type": "tool_use", "id": "other", "name": "bash", "input": {}}
        ]),
        "system_generated",
    )
    .await;
    let result =
        json!({"tool_use_id": "reused", "content": super::ACCEPTED_RESULT, "is_error": false});
    t.push("shared-result", "tool", result, "system_generated")
        .await;
    t.user("later", "Here are my answers:\nyes").await;
    assert!(t.migrate().await.is_empty());
}

#[tokio::test]
async fn identifies_the_ask_of_a_pending_wait_and_keeps_its_request_identity_absent() {
    let mut t = Transcript::at_193().await;
    t.ask("superseded", false).await;
    t.ask("pending", false).await;
    let mut state =
        json!({"type": "awaiting_user_response", "questions": [], "tool_use_id": "reused"});
    t.set_state(&state).await;
    assert!(t.migrate().await.is_empty());
    state["ask_message_id"] = json!("pending");
    assert_eq!(t.state().await, state);
}

#[tokio::test]
async fn leaves_other_states_alone() {
    let mut t = Transcript::at_193().await;
    t.ask("unresolved", false).await;
    t.set_state(&json!({"type": "idle"})).await;
    assert!(t.migrate().await.is_empty());
    assert_eq!(t.state().await, json!({"type": "idle"}));
}

#[tokio::test]
async fn an_undecodable_newest_agent_message_does_not_stop_startup() {
    let mut t = Transcript::at_193().await;
    t.ask("ask", false).await;
    t.push(
        "future",
        "agent",
        json!([{"type": "future_block"}]),
        "system_generated",
    )
    .await;
    let state = json!({"type": "awaiting_user_response", "questions": [], "tool_use_id": "reused"});
    t.set_state(&state).await;
    assert!(t.migrate().await.is_empty());
    assert_eq!(t.state().await["ask_message_id"], Value::Null);
}

#[tokio::test]
async fn blob_typed_rows_do_not_stop_startup_and_still_decode() {
    for bytes in [None, Some(vec![0xff_u8, 0xfe])] {
        let mut t = Transcript::at_193().await;
        t.ask("ask", false).await;
        t.user("reply", "Here are my answers:\nyes").await;
        t.ask("pending", false).await;
        t.set_state(
            &json!({"type": "awaiting_user_response", "questions": [], "tool_use_id": "reused"}),
        )
        .await;
        // Every row as a BLOB; optionally one undecodable, still found as an ask.
        sqlx::query("UPDATE messages SET content = CAST(content AS BLOB)")
            .execute(t.db.pool())
            .await
            .unwrap();
        if let Some(mut bytes) = bytes.clone() {
            bytes.extend_from_slice(b"ask_user_question");
            sqlx::query(
                "UPDATE messages SET content = ?1 WHERE message_id IN ('reply', 'pending')",
            )
            .bind(bytes)
            .execute(t.db.pool())
            .await
            .unwrap();
        }
        let rows = t.migrate().await;
        if bytes.is_none() {
            assert_eq!(rows, [row("ask", "answered", "reply")]);
            assert_eq!(t.state().await["ask_message_id"], json!("pending"));
        } else {
            assert!(rows.is_empty());
            assert_eq!(t.state().await["ask_message_id"], Value::Null);
        }
    }
}
