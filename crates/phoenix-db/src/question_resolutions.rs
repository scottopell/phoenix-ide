//! Which message settled which blocking structured question (REQ-AUQ-014).

use std::collections::HashMap;

use phoenix_core::domain::db_schema::{QuestionOutcome, QuestionResolution};
use sqlx::SqliteConnection;

use crate::{Database, DbError, DbResult};

/// Record the resolution in the transaction that inserts its message.
///
/// A crash after this commits but before the settled state does leaves the
/// conversation awaiting again; the reply it then accepts replaces this one.
pub(crate) async fn record(
    connection: &mut SqliteConnection,
    conversation_id: &str,
    resolution_message_id: &str,
    resolution: Option<&QuestionResolution>,
) -> DbResult<()> {
    let Some(resolution) = resolution else {
        return Ok(());
    };
    sqlx::query(
        "INSERT INTO question_resolutions
             (ask_message_id, conversation_id, tool_use_id, outcome, resolution_message_id)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(ask_message_id) DO UPDATE SET
             outcome = excluded.outcome,
             resolution_message_id = excluded.resolution_message_id",
    )
    .bind(&resolution.ask_message_id)
    .bind(conversation_id)
    .bind(&resolution.tool_use_id)
    .bind(resolution.outcome.as_str())
    .bind(resolution_message_id)
    .execute(connection)
    .await?;
    Ok(())
}

impl Database {
    /// The questions settled by these messages, keyed by the settling message.
    ///
    /// # Errors
    /// Returns [`DbError`] if the query fails or a row holds an unknown outcome.
    pub async fn question_resolutions(
        &self,
        resolution_message_ids: &[&str],
    ) -> DbResult<HashMap<String, QuestionResolution>> {
        if resolution_message_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let ids = serde_json::to_string(resolution_message_ids)
            .map_err(|error| DbError::Serialization(error.to_string()))?;
        let rows: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT resolution_message_id, ask_message_id, tool_use_id, outcome
             FROM question_resolutions
             WHERE resolution_message_id IN (SELECT value FROM json_each(?1))",
        )
        .bind(ids)
        .fetch_all(self.pool())
        .await?;
        rows.into_iter()
            .map(|(message_id, ask_message_id, tool_use_id, outcome)| {
                let outcome = QuestionOutcome::from_label(&outcome).ok_or_else(|| {
                    DbError::Serialization(format!("unknown question outcome {outcome}"))
                })?;
                Ok((
                    message_id,
                    QuestionResolution {
                        ask_message_id,
                        tool_use_id,
                        outcome,
                    },
                ))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use phoenix_core::domain::db_schema::{InputOrigin, MessageContent};
    use phoenix_core::domain::llm_types::ContentBlock;

    async fn settle(
        db: &Database,
        conversation_id: &str,
        ask_message_id: &str,
        outcome: QuestionOutcome,
        message_id: &str,
        sequence: i64,
    ) -> DbResult<()> {
        db.add_message_resolving_question(
            message_id,
            conversation_id,
            sequence,
            &MessageContent::user("answer"),
            None,
            None,
            &InputOrigin::UserApi,
            Some(&QuestionResolution {
                ask_message_id: ask_message_id.to_string(),
                tool_use_id: "reused".to_string(),
                outcome,
            }),
        )
        .await
        .map(|_| ())
    }

    async fn conversation_with_asks(asks: &[&str]) -> (Database, String) {
        let db = Database::open_in_memory().await.unwrap();
        let conversation = db
            .create_conversation("c", "c", "/tmp", true, None, None)
            .await
            .unwrap();
        for ask in asks {
            db.add_message(
                ask,
                &conversation.id,
                &MessageContent::agent(vec![ContentBlock::ToolUse {
                    id: "reused".into(),
                    name: "ask_user_question".into(),
                    input: serde_json::json!({}),
                }]),
                None,
                None,
            )
            .await
            .unwrap();
        }
        (db, conversation.id)
    }

    #[tokio::test]
    async fn repeated_tool_use_id_resolves_each_ask_to_its_own_reply() {
        let (db, id) = conversation_with_asks(&["ask-1", "ask-2"]).await;
        settle(&db, &id, "ask-1", QuestionOutcome::Answered, "reply-1", 10)
            .await
            .unwrap();
        settle(&db, &id, "ask-2", QuestionOutcome::Dismissed, "reply-2", 11)
            .await
            .unwrap();
        let found = db
            .question_resolutions(&["reply-1", "reply-2", "unrelated"])
            .await
            .unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found["reply-1"].ask_message_id, "ask-1");
        assert_eq!(found["reply-1"].outcome, QuestionOutcome::Answered);
        assert_eq!(found["reply-2"].ask_message_id, "ask-2");
        assert_eq!(found["reply-2"].outcome, QuestionOutcome::Dismissed);
    }

    #[tokio::test]
    async fn a_reply_accepted_again_replaces_the_uncommitted_one() {
        let (db, id) = conversation_with_asks(&["ask"]).await;
        settle(&db, &id, "ask", QuestionOutcome::Answered, "lost", 10)
            .await
            .unwrap();
        settle(&db, &id, "ask", QuestionOutcome::Dismissed, "kept", 11)
            .await
            .unwrap();
        let found = db.question_resolutions(&["lost", "kept"]).await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found["kept"].outcome, QuestionOutcome::Dismissed);
    }

    #[tokio::test]
    async fn a_refused_resolution_does_not_leave_its_message() {
        let (db, id) = conversation_with_asks(&[]).await;
        settle(&db, &id, "missing", QuestionOutcome::Answered, "reply", 10)
            .await
            .unwrap_err();
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn clearing_provider_replay_records_the_resolution_too() {
        let (db, id) = conversation_with_asks(&["ask"]).await;
        db.add_message_and_clear_provider_replay_with_origin(
            "reply",
            &id,
            10,
            &MessageContent::user("answer"),
            None,
            None,
            &InputOrigin::UserApi,
            Some(&QuestionResolution {
                ask_message_id: "ask".to_string(),
                tool_use_id: "reused".to_string(),
                outcome: QuestionOutcome::Answered,
            }),
            &phoenix_core::domain::sm_state::ConvState::LlmRequesting { attempt: 1 },
            chrono::Utc::now(),
        )
        .await
        .unwrap();
        assert_eq!(db.question_resolutions(&["reply"]).await.unwrap().len(), 1);
    }
}
