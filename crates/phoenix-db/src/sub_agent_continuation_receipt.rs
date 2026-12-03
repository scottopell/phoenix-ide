use super::{ConvState, Database, DbError, DbResult, Message, MessageContent};
use crate::workflow::LocalAuthorityResult;
use chrono::{DateTime, Utc};
use phoenix_core::domain::sub_agent_result::continued_child_result;
use phoenix_core::domain::tool_result_identity::tool_result_message_id;
use sqlx::{Sqlite, Transaction};

pub(crate) async fn accept_continuations_in_tool_round(
    tx: &mut Transaction<'_, Sqlite>,
    assistant: &Message,
    results: &[Message],
    accepted_at: DateTime<Utc>,
) -> DbResult<()> {
    use phoenix_core::domain::llm_types::ContentBlock;
    let MessageContent::Agent(blocks) = &assistant.content else {
        return Ok(());
    };
    for tool_id in blocks.iter().filter_map(|block| {
        if let ContentBlock::ToolUse { id, name, .. } = block {
            (name == "continue_subagent").then_some(id)
        } else {
            None
        }
    }) {
        let run = sqlx::query_as::<_, (String, String, Option<String>, String, Option<i64>)>(
            "SELECT r.run_id, r.child_conversation_id, r.terminal_cause,
                    COALESCE(r.superseded_terminal_state, child.state),
                    r.parent_accepted_at_unix_micros
             FROM sub_agent_runs r
             JOIN sub_agent_batches b ON b.batch_id = r.batch_id
             JOIN conversations child ON child.id = r.child_conversation_id
             WHERE b.parent_conversation_id = ?1 AND b.origin_assistant_message_id = ?2
               AND b.origin_tool_use_id = ?3 AND r.predecessor_run_id IS NOT NULL",
        )
        .bind(&assistant.conversation_id)
        .bind(&assistant.message_id)
        .bind(tool_id)
        .fetch_optional(&mut **tx)
        .await?;
        let Some((run_id, child_id, terminal_cause, state, already_accepted)) = run else {
            continue;
        };
        let state: ConvState = serde_json::from_str(&state)
            .map_err(|error| DbError::Serialization(error.to_string()))?;
        let outcome = terminal_cause
            .as_deref()
            .map(super::SubAgentTerminalCause::from_db_str)
            .transpose()?
            .and_then(|cause| {
                super::sub_agent_lifecycle::terminal_sub_agent_outcome(state, Some(cause))
            })
            .ok_or_else(|| {
                DbError::Serialization(
                    "continuation tool round has no exact terminal outcome".into(),
                )
            })?;
        let expected = continued_child_result(tool_id.clone(), &child_id, &run_id, &outcome);
        let result_id = tool_result_message_id(&assistant.message_id, tool_id);
        if !results.iter().any(|message| {
            message.message_id == result_id
                && message.conversation_id == assistant.conversation_id
                && message.content == MessageContent::tool(tool_id, expected.output(), false)
                && message.display_data.as_ref() == expected.display_data()
        }) {
            return Err(DbError::Serialization(
                "continuation result does not match its exact terminal run".into(),
            ));
        }
        if already_accepted.is_none() {
            sqlx::query(
                "UPDATE sub_agent_runs SET parent_accepted_at_unix_micros = ?2 WHERE run_id = ?1",
            )
            .bind(&run_id)
            .bind(accepted_at.timestamp_micros())
            .execute(&mut **tx)
            .await?;
        }
    }
    Ok(())
}

impl Database {
    /// Accept a continuation held among completed results of an open tool round.
    pub async fn accept_held_continued_child_result(
        &self,
        parent_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        run_id: &str,
        accepted_at: DateTime<Utc>,
    ) -> LocalAuthorityResult<DbResult<()>> {
        let inputs = async {
            let origin = self
                .sub_agent_continuation_origin(run_id)
                .await?
                .filter(|origin| origin.parent_conversation_id == parent_id)
                .ok_or_else(|| {
                    DbError::Serialization("continuation result belongs to a different call".into())
                })?;
            let outcome = self
                .sub_agent_terminal_outcome_for_run(run_id)
                .await?
                .ok_or_else(|| {
                    DbError::Serialization("continuation has no terminal outcome".into())
                })?;
            Ok::<_, DbError>((origin, outcome))
        }
        .await;
        let (origin, outcome) = match inputs {
            Ok(inputs) => inputs,
            Err(error) => return LocalAuthorityResult::DurableFactEstablished(Err(error)),
        };
        let expected = continued_child_result(
            origin.tool_use_id,
            &origin.child_conversation_id,
            run_id,
            &outcome,
        );
        if !matches!(state, ConvState::ToolExecuting { completed_results, assistant_message, .. }
            if assistant_message.message_id == origin.assistant_message_id
                && completed_results.iter().any(|entry| entry.finalized() == Some(&expected)))
        {
            return LocalAuthorityResult::DurableFactEstablished(Err(DbError::Serialization(
                "retained continuation result differs from its exact call".into(),
            )));
        }
        self.update_parent_state_and_accept_sub_agent(
            parent_id,
            state,
            state_updated_at,
            run_id,
            accepted_at,
        )
        .await
        .map_established(|_| ())
    }
}
