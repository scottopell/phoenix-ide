//! Which message settled which blocking structured question (REQ-AUQ-014).

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use phoenix_core::domain::db_schema::{
    AskReference, InputOrigin, Message, MessageContent, MessageType, QuestionOutcome,
    QuestionResolution,
};
use phoenix_core::domain::llm_types::ContentBlock;
use phoenix_core::domain::provider_replay::ProviderReplayUpdate;
use phoenix_core::domain::sm_state::ConvState;
use phoenix_workflow::TurnCommand;
use sqlx::{Sqlite, SqliteConnection, Transaction};

use crate::{Database, DbError, DbResult};

/// Everything one question settlement commits together.
#[derive(Debug, Clone)]
pub struct QuestionSettlementInput {
    pub message: Message,
    pub ask: AskReference,
    pub outcome: QuestionOutcome,
    pub state: ConvState,
    pub state_updated_at: DateTime<Utc>,
    pub replay_update: Option<ProviderReplayUpdate>,
    /// Ends the active direct turn, whose terminal projection writes the state.
    pub terminal: Option<TurnCommand>,
}

pub(crate) async fn record_settlement_tx(
    tx: &mut Transaction<'_, Sqlite>,
    input: &QuestionSettlementInput,
) -> DbResult<()> {
    let message = &input.message;
    crate::insert_message_tx(tx, message).await?;
    if matches!(
        message.origin,
        InputOrigin::UserApi | InputOrigin::SlackGateway { .. }
    ) {
        sqlx::query("INSERT INTO steering_execution_occurrences(conversation_id,message_id,source_kind) VALUES (?1,?2,'interaction_response') ON CONFLICT(conversation_id) DO UPDATE SET message_id = excluded.message_id, source_kind = 'interaction_response'")
            .bind(&message.conversation_id)
            .bind(&message.message_id)
            .execute(&mut **tx)
            .await?;
    }
    let ask_message_id = match &input.ask.message_id {
        Some(message_id) => Some(message_id.clone()),
        None => newest_ask_message_id(tx, &message.conversation_id, &input.ask.tool_use_id).await?,
    };
    let Some(ask_message_id) = ask_message_id else {
        tracing::warn!(
            conversation_id = %message.conversation_id,
            "settled question has no asking message; recording no resolution"
        );
        return Ok(());
    };
    // `SELECT … WHERE` refuses an ask that belongs to another conversation.
    let inserted = sqlx::query(
        "INSERT INTO question_resolutions
             (ask_message_id, conversation_id, tool_use_id, outcome, resolution_message_id)
         SELECT message_id, conversation_id, ?3, ?4, ?5 FROM messages
         WHERE message_id = ?1 AND conversation_id = ?2
         ON CONFLICT(ask_message_id) DO UPDATE SET
             outcome = excluded.outcome,
             resolution_message_id = excluded.resolution_message_id",
    )
    .bind(&ask_message_id)
    .bind(&message.conversation_id)
    .bind(&input.ask.tool_use_id)
    .bind(input.outcome.as_str())
    .bind(&message.message_id)
    .execute(&mut **tx)
    .await?;
    if inserted.rows_affected() != 1 {
        return Err(DbError::Serialization(format!(
            "asking message {ask_message_id} is not in conversation {}",
            message.conversation_id
        )));
    }
    Ok(())
}

pub(crate) async fn write_settled_state_tx(
    tx: &mut Transaction<'_, Sqlite>,
    input: &QuestionSettlementInput,
) -> DbResult<()> {
    let id = input.message.conversation_id.as_str();
    let previous_kind: String =
        sqlx::query_scalar("SELECT state_kind FROM conversations WHERE id = ?1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await?;
    crate::coordinator_watches::record_wait_entry_tx(tx, id, &input.state).await?;
    crate::write_conversation_state_tx(tx, id, &input.state, input.state_updated_at).await?;
    if previous_kind != crate::conv_state_kind(&input.state) {
        crate::record_initial_execution_outcome_tx(tx, id, &input.state).await?;
    }
    if let Some(update) = &input.replay_update {
        crate::provider_replay::apply_replay_tx(tx, id, update).await?;
    }
    Ok(())
}

/// The newest agent message of the transcript, when it made this tool call.
/// Only the newest one can be what a wait is waiting on.
pub(crate) async fn newest_ask_message_id(
    connection: &mut SqliteConnection,
    conversation_id: &str,
    tool_use_id: &str,
) -> DbResult<Option<String>> {
    let newest: Option<(String, String)> = sqlx::query_as(
        "SELECT message_id, content FROM messages
         WHERE conversation_id = ?1 AND message_type = 'agent'
         ORDER BY sequence_id DESC LIMIT 1",
    )
    .bind(conversation_id)
    .fetch_optional(connection)
    .await?;
    let Some((message_id, content)) = newest else {
        return Ok(None);
    };
    let content = serde_json::from_str(&content)
        .map_err(|error| DbError::Serialization(error.to_string()))?;
    let content = MessageContent::from_stored_json(MessageType::Agent, content)
        .map_err(DbError::Serialization)?;
    Ok((ask_tool_use_id(&content) == Some(tool_use_id)).then_some(message_id))
}

/// The tool-use identity of a message whose only tool call asks the user.
pub(crate) fn ask_tool_use_id(content: &MessageContent) -> Option<&str> {
    let MessageContent::Agent(blocks) = content else {
        return None;
    };
    let mut calls = blocks.iter().filter_map(|block| {
        if let ContentBlock::ToolUse { id, name, .. } = block {
            Some((id, name))
        } else {
            None
        }
    });
    let (id, name) = calls.next()?;
    (calls.next().is_none() && name == "ask_user_question").then_some(id.as_str())
}

impl Database {
    /// Commit a question's settling message, resolution and settled state.
    ///
    /// # Errors
    /// Returns [`DbError`] and commits nothing if any part fails.
    pub async fn settle_question(&self, input: &QuestionSettlementInput) -> DbResult<()> {
        self.workflow_repository()
            .settle_question_atomically(input)
            .await
    }

    /// Fill in the asking message of a wait that predates ask identities.
    ///
    /// # Errors
    /// Returns [`DbError`] if the transcript cannot be read.
    pub async fn identify_pending_ask(
        &self,
        conversation_id: &str,
        state: &mut ConvState,
    ) -> DbResult<()> {
        if let ConvState::AwaitingUserResponse {
            tool_use_id,
            ask_message_id: ask_message_id @ None,
            ..
        } = state
        {
            let mut connection = self.pool().acquire().await?;
            *ask_message_id =
                newest_ask_message_id(&mut connection, conversation_id, tool_use_id).await?;
        }
        Ok(())
    }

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
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT resolution_message_id, ask_message_id, outcome
             FROM question_resolutions
             WHERE resolution_message_id IN (SELECT value FROM json_each(?1))",
        )
        .bind(ids)
        .fetch_all(self.pool())
        .await?;
        rows.into_iter()
            .map(|(message_id, ask_message_id, outcome)| {
                let outcome = QuestionOutcome::from_label(&outcome).ok_or_else(|| {
                    DbError::Serialization(format!("unknown question outcome {outcome}"))
                })?;
                Ok((
                    message_id,
                    QuestionResolution {
                        ask_message_id,
                        outcome,
                    },
                ))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
