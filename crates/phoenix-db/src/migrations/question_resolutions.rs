use serde_json::Value;
use sqlx::{Row, Sqlite, SqliteConnection, Transaction};

use crate::{DbError, DbResult};

const DISMISSED_MARKER: &str = "[ask-user-question-dismissed]";

struct Ask {
    message_id: String,
    conversation_id: String,
    sequence: i64,
    tool_use_id: String,
}

enum Settlement {
    Rejected,
    Unresolved,
    Resolved {
        outcome: &'static str,
        message_id: String,
    },
}

pub(super) async fn run(tx: &mut Transaction<'_, Sqlite>) -> DbResult<()> {
    for ask in historical_asks(tx).await? {
        match settlement(tx, &ask).await? {
            Settlement::Rejected => {}
            Settlement::Resolved {
                outcome,
                message_id,
            } => {
                sqlx::query(
                    "INSERT INTO question_resolutions
                         (ask_message_id, conversation_id, tool_use_id, outcome, resolution_message_id)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )
                .bind(&ask.message_id)
                .bind(&ask.conversation_id)
                .bind(&ask.tool_use_id)
                .bind(outcome)
                .bind(message_id)
                .execute(&mut **tx)
                .await?;
            }
            Settlement::Unresolved => identify_pending_wait(tx, &ask).await?,
        }
    }
    Ok(())
}

fn parse(json: &str) -> DbResult<Value> {
    serde_json::from_str(json).map_err(|error| DbError::Serialization(error.to_string()))
}

async fn historical_asks(connection: &mut SqliteConnection) -> DbResult<Vec<Ask>> {
    let rows: Vec<(String, String, i64, String)> = sqlx::query_as(
        "SELECT message_id, conversation_id, sequence_id, content FROM messages
         WHERE message_type = 'agent' AND instr(content, 'ask_user_question') > 0
         ORDER BY conversation_id, sequence_id",
    )
    .fetch_all(connection)
    .await?;
    let mut asks = Vec::new();
    for (message_id, conversation_id, sequence_id, content) in rows {
        let content = parse(&content)?;
        let calls: Vec<&Value> = content
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| block["type"] == "tool_use")
            .collect();
        // An ask accepted beside another call is unrepresentable (REQ-AUQ-005).
        if let [call] = calls[..] {
            if call["name"] == "ask_user_question" {
                if let Some(tool_use_id) = call["id"].as_str() {
                    asks.push(Ask {
                        tool_use_id: tool_use_id.to_string(),
                        message_id,
                        conversation_id,
                        sequence: sequence_id,
                    });
                }
            }
        }
    }
    Ok(asks)
}

async fn settlement(connection: &mut SqliteConnection, ask: &Ask) -> DbResult<Settlement> {
    let mut accepted = false;
    let mut after = ask.sequence;
    while let Some(row) = sqlx::query(
        "SELECT message_id, sequence_id, message_type, content, origin_kind FROM messages
         WHERE conversation_id = ?1 AND sequence_id > ?2 ORDER BY sequence_id LIMIT 1",
    )
    .bind(&ask.conversation_id)
    .bind(after)
    .fetch_optional(&mut *connection)
    .await?
    {
        after = row.try_get("sequence_id")?;
        let message_type: String = row.try_get("message_type")?;
        let content: String = row.try_get("content")?;
        match message_type.as_str() {
            "tool" => {
                let result = parse(&content)?;
                if result["tool_use_id"] == ask.tool_use_id.as_str() {
                    if result["is_error"] != false {
                        return Ok(Settlement::Rejected);
                    }
                    accepted = true;
                }
            }
            "system" => {
                if accepted && parse(&content)?["text"] == DISMISSED_MARKER {
                    return Ok(Settlement::Resolved {
                        outcome: "dismissed",
                        message_id: row.try_get("message_id")?,
                    });
                }
            }
            "user" if accepted => {
                let origin: String = row.try_get("origin_kind")?;
                let answer = parse(&content)?["is_meta"] != true
                    && !matches!(
                        origin.as_str(),
                        "system_generated"
                            | "scheduled_reminder"
                            | "subscription_event"
                            | "sub_agent_task"
                    );
                return Ok(if answer {
                    Settlement::Resolved {
                        outcome: "answered",
                        message_id: row.try_get("message_id")?,
                    }
                } else {
                    Settlement::Unresolved
                });
            }
            _ => break,
        }
    }
    Ok(if accepted {
        Settlement::Unresolved
    } else {
        Settlement::Rejected
    })
}

/// Give a wait that predates ask identities the message that asked it.
async fn identify_pending_wait(connection: &mut SqliteConnection, ask: &Ask) -> DbResult<()> {
    let state: String = sqlx::query_scalar("SELECT state FROM conversations WHERE id = ?1")
        .bind(&ask.conversation_id)
        .fetch_one(&mut *connection)
        .await?;
    let mut state = parse(&state)?;
    if state["type"] != "awaiting_user_response" || state["tool_use_id"] != ask.tool_use_id.as_str()
    {
        return Ok(());
    }
    // Asks are visited in order, so the newest unresolved one is written last.
    state["ask_message_id"] = Value::from(ask.message_id.as_str());
    sqlx::query("UPDATE conversations SET state = ?1 WHERE id = ?2")
        .bind(state.to_string())
        .bind(&ask.conversation_id)
        .execute(connection)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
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
            let result = json!({"tool_use_id": "reused", "content": "r", "is_error": is_error});
            self.push(&format!("{id}-result"), "tool", result, "system_generated")
                .await;
        }

        async fn user(&mut self, id: &str, origin: &str) {
            self.push(id, "user", json!({"text": "hello"}), origin)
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
        let transition = include_str!("../../../phoenix-state-machine/src/transition.rs");
        assert!(transition.contains(&format!(
            "USER_QUESTION_DISMISSED_MARKER: &str = \"{}\"",
            super::DISMISSED_MARKER
        )));
    }

    #[tokio::test]
    async fn backfills_each_ask_from_what_first_follows_its_tool_round() {
        let mut t = Transcript::at_193().await;
        t.ask("a-answered", false).await;
        t.system("restart", "server restarted").await;
        t.user("a-reply", "unknown_historical").await;
        t.ask("b-dismissed", false).await;
        t.system("b-marker", super::DISMISSED_MARKER).await;
        t.user("b-later", "user_api").await;
        t.ask("c-malformed", true).await;
        t.ask("d-coordinator", false).await;
        t.user("d-reply", "internal_conversation").await;
        t.ask("e-machine", false).await;
        t.user("e-result", "system_generated").await;
        t.user("e-later", "user_api").await;
        t.ask("f-superseded", false).await;
        t.ask("g-unresolved", false).await;
        assert_eq!(
            t.migrate().await,
            [
                row("a-answered", "answered", "a-reply"),
                row("b-dismissed", "dismissed", "b-marker"),
                row("d-coordinator", "answered", "d-reply"),
            ]
        );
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
        let result = json!({"tool_use_id": "reused", "content": "r", "is_error": false});
        t.push("shared-result", "tool", result, "system_generated")
            .await;
        t.user("later", "user_api").await;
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
}
