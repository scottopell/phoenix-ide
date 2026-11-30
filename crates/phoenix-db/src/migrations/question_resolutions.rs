//! Migration 194 backfill. Matching on text is confined to this module: rows
//! written before the relation existed carry no other evidence.

use phoenix_core::domain::db_schema::{MessageContent, MessageType, QuestionOutcome};
use phoenix_core::domain::sm_state::ConvState;
use sqlx::{Row, Sqlite, SqliteConnection, Transaction};

use crate::question_resolutions::{ask_tool_use_id, newest_ask_message_id};
use crate::{DbError, DbResult};

const ACCEPTED_RESULT: &str = "Awaiting user response. See following message for answers.";
const ANSWER_PREFIXES: [&str; 2] = [
    "Here are my answers:\n",
    "The Coordinator answered your questions for the user:\n",
];
const DISMISSED_MARKER: &str = "[ask-user-question-dismissed]";
const SYSTEM_DECLINE: &str = "User declined to answer questions.";
const USER_DECLINE: &str =
    "I declined to answer those questions. Please proceed using your own judgment.";

struct Ask {
    message: String,
    conversation: String,
    sequence: i64,
    tool_use_id: String,
}

pub(super) async fn run(tx: &mut Transaction<'_, Sqlite>) -> DbResult<()> {
    for ask in historical_asks(tx).await? {
        if let Some((outcome, message_id)) = resolution(tx, &ask).await? {
            sqlx::query(
                "INSERT INTO question_resolutions
                     (ask_message_id, conversation_id, tool_use_id, outcome, resolution_message_id)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )
            .bind(&ask.message)
            .bind(&ask.conversation)
            .bind(&ask.tool_use_id)
            .bind(outcome.as_str())
            .bind(message_id)
            .execute(&mut **tx)
            .await?;
        }
    }
    identify_pending_waits(tx).await
}

/// Content this build cannot decode is no evidence either way, and must not
/// stop the server from starting.
fn decode(message_type: MessageType, message_id: &str, content: &[u8]) -> Option<MessageContent> {
    serde_json::from_slice(content)
        .map_err(|error| error.to_string())
        .and_then(|value| MessageContent::from_stored_json(message_type, value))
        .map_err(|error| {
            tracing::warn!(message_id, %error, "question backfill skips undecodable message");
        })
        .ok()
}

async fn historical_asks(connection: &mut SqliteConnection) -> DbResult<Vec<Ask>> {
    let rows: Vec<(String, String, i64, Vec<u8>)> = sqlx::query_as(
        "SELECT message_id, conversation_id, sequence_id, CAST(content AS BLOB) FROM messages
         WHERE message_type = 'agent' AND instr(content, 'ask_user_question') > 0",
    )
    .fetch_all(connection)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(message, conversation, sequence, content)| {
            let content = decode(MessageType::Agent, &message, &content)?;
            let tool_use_id = ask_tool_use_id(&content)?.to_string();
            Some(Ask {
                message,
                conversation,
                sequence,
                tool_use_id,
            })
        })
        .collect())
}

async fn resolution(
    connection: &mut SqliteConnection,
    ask: &Ask,
) -> DbResult<Option<(QuestionOutcome, String)>> {
    let mut accepted = false;
    let mut after = ask.sequence;
    while let Some(row) = sqlx::query(
        "SELECT message_id, sequence_id, message_type, CAST(content AS BLOB) AS content FROM messages
         WHERE conversation_id = ?1 AND sequence_id > ?2 ORDER BY sequence_id LIMIT 1",
    )
    .bind(&ask.conversation)
    .bind(after)
    .fetch_optional(&mut *connection)
    .await?
    {
        after = row.try_get("sequence_id")?;
        let message_id: String = row.try_get("message_id")?;
        let message_type = match row.try_get::<String, _>("message_type")?.as_str() {
            "tool" => MessageType::Tool,
            "system" => MessageType::System,
            "user" => MessageType::User,
            "error" => MessageType::Error,
            _ => return Ok(None),
        };
        match decode(message_type, &message_id, &row.try_get::<Vec<u8>, _>("content")?) {
            Some(MessageContent::Tool(result)) if result.tool_use_id == ask.tool_use_id => {
                accepted = !result.is_error && result.content() == ACCEPTED_RESULT;
                if !accepted {
                    return Ok(None);
                }
            }
            Some(MessageContent::System(system))
                if accepted
                    && (system.text == DISMISSED_MARKER || system.text == SYSTEM_DECLINE) =>
            {
                return Ok(Some((QuestionOutcome::Dismissed, message_id)));
            }
            Some(MessageContent::User(user)) if accepted && user.text == USER_DECLINE => {
                return Ok(Some((QuestionOutcome::Dismissed, message_id)));
            }
            Some(MessageContent::User(user))
                if accepted
                    && ANSWER_PREFIXES
                        .iter()
                        .any(|prefix| user.text.starts_with(prefix)) =>
            {
                return Ok(Some((QuestionOutcome::Answered, message_id)));
            }
            Some(MessageContent::User(_)) | None => return Ok(None),
            Some(_) => {}
        }
    }
    Ok(None)
}

/// Give each wait that predates ask identities the message that asked it, so
/// clients reading persisted state can show it as pending.
async fn identify_pending_waits(connection: &mut SqliteConnection) -> DbResult<()> {
    let waits: Vec<(String, Vec<u8>)> = sqlx::query_as(
        "SELECT id, CAST(state AS BLOB) FROM conversations WHERE state_kind = 'awaiting_user_response'",
    )
    .fetch_all(&mut *connection)
    .await?;
    for (id, state) in waits {
        let Ok(ConvState::AwaitingUserResponse {
            questions,
            tool_use_id,
            ask_message_id: None,
            request_authority,
        }) = serde_json::from_slice(&state)
        else {
            continue;
        };
        let ask_message_id = newest_ask_message_id(connection, &id, &tool_use_id).await?;
        let state = ConvState::AwaitingUserResponse {
            questions,
            tool_use_id,
            ask_message_id,
            request_authority,
        };
        let state = serde_json::to_string(&state)
            .map_err(|error| DbError::Serialization(error.to_string()))?;
        sqlx::query("UPDATE conversations SET state = ?1 WHERE id = ?2")
            .bind(state)
            .bind(id)
            .execute(&mut *connection)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
