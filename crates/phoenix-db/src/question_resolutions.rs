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

use crate::workflow::LocalAuthorityResult;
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

/// What a settlement established. Inability to establish any of these is
/// [`LocalAuthorityResult::DurableFactUnclassified`], never an ordinary error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuestionSettlementOutcome {
    Committed,
    /// Nothing was written, and the question still waits.
    NotCommitted(String),
    /// Nothing was written: the conversation no longer waits on this question.
    NotWaiting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettlementWrite {
    Written,
    NotWaiting,
}

/// A persisted wait on one particular ask and request.
struct PersistedWait {
    ask_message_id: Option<String>,
}

fn waits_on(persisted: &[u8], ask: &AskReference) -> Option<PersistedWait> {
    let Ok(ConvState::AwaitingUserResponse {
        tool_use_id,
        ask_message_id,
        request_authority,
        ..
    }) = serde_json::from_slice(persisted)
    else {
        return None;
    };
    let same_ask = match (&ask_message_id, &ask.message_id) {
        (Some(persisted), Some(asked)) => persisted == asked,
        // A wait from before ask identities was identified only in memory.
        (None, _) | (_, None) => true,
    };
    (same_ask && tool_use_id == ask.tool_use_id && request_authority == ask.request_authority)
        .then_some(PersistedWait { ask_message_id })
}

async fn persisted_state(
    connection: &mut SqliteConnection,
    conversation_id: &str,
) -> DbResult<Option<Vec<u8>>> {
    Ok(
        sqlx::query_scalar("SELECT CAST(state AS BLOB) FROM conversations WHERE id = ?1")
            .bind(conversation_id)
            .fetch_optional(connection)
            .await?,
    )
}

pub(crate) async fn record_settlement_tx(
    tx: &mut Transaction<'_, Sqlite>,
    input: &QuestionSettlementInput,
) -> DbResult<SettlementWrite> {
    let message = &input.message;
    let Some(wait) = persisted_state(tx, &message.conversation_id)
        .await?
        .and_then(|state| waits_on(&state, &input.ask))
    else {
        return Ok(SettlementWrite::NotWaiting);
    };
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
    let ask_message_id = match wait.ask_message_id.or_else(|| input.ask.message_id.clone()) {
        Some(message_id) => Some(message_id),
        None => newest_ask_message_id(tx, &message.conversation_id, &input.ask.tool_use_id).await?,
    };
    let Some(ask_message_id) = ask_message_id else {
        tracing::warn!(
            conversation_id = %message.conversation_id,
            "settled question has no asking message; recording no resolution"
        );
        return Ok(SettlementWrite::Written);
    };
    // `SELECT … WHERE` refuses an ask that belongs to another conversation. A
    // row can already exist only for a wait whose earlier answer committed
    // before settlements were atomic; the conversation still waits, so this
    // reply is the one it proceeds from.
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
    Ok(SettlementWrite::Written)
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
    let newest: Option<(String, Vec<u8>)> = sqlx::query_as(
        "SELECT message_id, CAST(content AS BLOB) FROM messages
         WHERE conversation_id = ?1 AND message_type = 'agent'
         ORDER BY sequence_id DESC LIMIT 1",
    )
    .bind(conversation_id)
    .fetch_optional(connection)
    .await?;
    let Some((message_id, content)) = newest else {
        return Ok(None);
    };
    let content = serde_json::from_slice(&content)
        .map_err(|error| error.to_string())
        .and_then(|content| MessageContent::from_stored_json(MessageType::Agent, content));
    let content = match content {
        Ok(content) => content,
        Err(error) => {
            tracing::warn!(%message_id, %error, "undecodable agent message identifies no ask");
            return Ok(None);
        }
    };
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
    /// Whether this transcript already holds the message a question answer was
    /// recorded under. Unlike the resolution table, this also covers waits that
    /// predate ask identities.
    ///
    /// # Errors
    /// Returns a database error.
    pub async fn transcript_has_message(
        &self,
        conversation_id: &str,
        message_id: &str,
    ) -> DbResult<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE conversation_id = ?1 AND message_id = ?2)",
        )
        .bind(conversation_id)
        .bind(message_id)
        .fetch_one(self.pool())
        .await?)
    }

    /// Commit a question's settling message, resolution and settled state, or
    /// establish that nothing was committed.
    pub async fn settle_question(
        &self,
        input: &QuestionSettlementInput,
    ) -> LocalAuthorityResult<QuestionSettlementOutcome> {
        match self
            .workflow_repository()
            .settle_question_atomically(input)
            .await
        {
            Ok(SettlementWrite::Written) => {
                LocalAuthorityResult::DurableFactEstablished(QuestionSettlementOutcome::Committed)
            }
            Ok(SettlementWrite::NotWaiting) => {
                LocalAuthorityResult::DurableFactEstablished(QuestionSettlementOutcome::NotWaiting)
            }
            Err(error) => self.classify_settlement(input, &error.to_string()).await,
        }
    }

    /// The one exact classification read after a settlement command errored.
    pub(crate) async fn classify_settlement(
        &self,
        input: &QuestionSettlementInput,
        command_error: &str,
    ) -> LocalAuthorityResult<QuestionSettlementOutcome> {
        match self.read_settlement(input, command_error).await {
            Ok(Some(outcome)) => LocalAuthorityResult::DurableFactEstablished(outcome),
            Ok(None) => {
                tracing::error!(%command_error, "question settlement evidence is incomplete");
                LocalAuthorityResult::DurableFactUnclassified
            }
            Err(error) => {
                tracing::error!(%command_error, %error, "question settlement probe failed");
                LocalAuthorityResult::DurableFactUnclassified
            }
        }
    }

    async fn read_settlement(
        &self,
        input: &QuestionSettlementInput,
        command_error: &str,
    ) -> DbResult<Option<QuestionSettlementOutcome>> {
        let mut tx = self.pool().begin().await?;
        let message_id = &input.message.message_id;
        let present: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM messages WHERE message_id = ?1)")
                .bind(message_id)
                .fetch_one(&mut *tx)
                .await?;
        let state = persisted_state(&mut tx, &input.message.conversation_id).await?;
        let recorded: Option<(String, String)> = sqlx::query_as(
            "SELECT tool_use_id, outcome FROM question_resolutions
             WHERE resolution_message_id = ?1 AND conversation_id = ?2",
        )
        .bind(message_id)
        .bind(&input.message.conversation_id)
        .fetch_optional(&mut *tx)
        .await?;
        let waits = state
            .as_deref()
            .is_some_and(|state| waits_on(state, &input.ask).is_some());
        Ok(match (present, recorded) {
            (false, None) if waits => Some(QuestionSettlementOutcome::NotCommitted(
                command_error.to_string(),
            )),
            (false, None) => Some(QuestionSettlementOutcome::NotWaiting),
            (true, Some((tool_use_id, outcome)))
                if tool_use_id == input.ask.tool_use_id && outcome == input.outcome.as_str() =>
            {
                Some(QuestionSettlementOutcome::Committed)
            }
            // No ask could be identified, so only the state can prove it.
            (true, None)
                if state.as_deref().is_some_and(|state| {
                    serde_json::from_slice::<ConvState>(state)
                        .is_ok_and(|state| state == input.state)
                }) =>
            {
                Some(QuestionSettlementOutcome::Committed)
            }
            _ => None,
        })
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
