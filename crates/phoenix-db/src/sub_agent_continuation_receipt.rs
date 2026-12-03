use super::{ConvState, Database, DbError, DbResult, MessageContent};
use crate::workflow::LocalAuthorityResult;
use chrono::{DateTime, Utc};
use phoenix_core::domain::sub_agent_result::continued_child_result;
use phoenix_core::domain::tool_result_identity::tool_result_message_id;

#[derive(Clone, Debug)]
pub struct ContinuedChildReceipt {
    pub message_id: String,
    pub content: MessageContent,
    pub display_data: serde_json::Value,
    pub transcript_generation: i64,
}

impl Database {
    pub async fn persist_continued_child_result(
        &self,
        parent_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        run_id: &str,
        accepted_at: DateTime<Utc>,
    ) -> LocalAuthorityResult<DbResult<Option<ContinuedChildReceipt>>> {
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
        let result = continued_child_result(
            origin.tool_use_id.clone(),
            &origin.child_conversation_id,
            run_id,
            &outcome,
        );
        if let ConvState::ToolExecuting {
            completed_results,
            assistant_message,
            ..
        } = state
        {
            if assistant_message.message_id != origin.assistant_message_id
                || !completed_results
                    .iter()
                    .any(|entry| entry.finalized() == Some(&result))
            {
                return LocalAuthorityResult::DurableFactEstablished(Err(DbError::Serialization(
                    "retained continuation result differs from its exact call".into(),
                )));
            }
            return self
                .update_parent_state_and_accept_sub_agent(
                    parent_id,
                    state,
                    state_updated_at,
                    run_id,
                    accepted_at,
                )
                .await
                .map_established(|_| None);
        }
        let message_id = tool_result_message_id(&origin.assistant_message_id, &origin.tool_use_id);
        let content = MessageContent::tool(&origin.tool_use_id, result.output(), false);
        let display_data = result
            .display_data()
            .expect("continuation result carries display data")
            .clone();
        let encoded = content.to_stored_json().to_string();
        let display = display_data.to_string();
        let (mut tx, _) = match self
            .prepare_parent_state_and_sub_agent_acceptance(
                parent_id,
                state,
                state_updated_at,
                run_id,
                accepted_at,
            )
            .await
        {
            Ok(prepared) => prepared,
            Err(error) => return LocalAuthorityResult::DurableFactEstablished(Err(error)),
        };
        let write = async {
            let message = sqlx::query(
                "UPDATE messages SET content = ?3, display_data = ?4
                 WHERE conversation_id = ?1 AND message_id = ?2 AND message_type = 'tool'
                 RETURNING message_id, conversation_id, sequence_id, message_type, content, display_data,
                    usage_data, created_at, origin_kind, origin_product_conversation_id, origin_transcript_id,
                    origin_subscription_event_id, origin_source_instance_id, origin_source_message_id,
                    origin_source_tool_use_id, origin_slack_request_id, origin_reminder_id",
            )
            .bind(parent_id)
            .bind(&message_id)
            .bind(&encoded)
            .bind(&display)
            .try_map(super::parse_message_row)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| DbError::MessageNotFound(message_id.clone()))?;
            super::retrieval::fts_upsert_conn(
                &mut tx,
                &message,
                super::retrieval::FtsObservation::ParentTransaction(
                    super::sqlite_telemetry::ParentSqliteObserver::UninstrumentedNested,
                ),
            ).await?;
            Ok(sqlx::query_scalar::<_, i64>(
                "UPDATE conversations SET transcript_generation = transcript_generation + 1
                 WHERE id = ?1 RETURNING transcript_generation",
            )
            .bind(parent_id)
            .fetch_one(&mut *tx)
            .await?)
        }.await;
        let receipt = |transcript_generation| ContinuedChildReceipt {
            message_id: message_id.clone(),
            content: content.clone(),
            display_data: display_data.clone(),
            transcript_generation,
        };
        let failure = match write {
            Ok(generation) => match tx.commit().await {
                Ok(()) => {
                    return LocalAuthorityResult::DurableFactEstablished(Ok(Some(receipt(
                        generation,
                    ))))
                }
                Err(error) => error.into(),
            },
            Err(error) => {
                if tx.rollback().await.is_ok() {
                    return LocalAuthorityResult::DurableFactEstablished(Err(error));
                }
                error
            }
        };
        let classification = sqlx::query_as::<_, (Option<i64>, i64, bool)>(
            "SELECT r.parent_accepted_at_unix_micros, c.transcript_generation,
                    EXISTS(SELECT 1 FROM messages m WHERE m.conversation_id = c.id
                        AND m.message_id = ?3 AND m.content = ?4 AND m.display_data = ?5)
             FROM sub_agent_runs r JOIN sub_agent_batches b ON b.batch_id = r.batch_id
             JOIN conversations c ON c.id = b.parent_conversation_id
             WHERE r.run_id = ?1 AND c.id = ?2",
        )
        .bind(run_id)
        .bind(parent_id)
        .bind(&message_id)
        .bind(&encoded)
        .bind(&display)
        .fetch_one(&self.pool)
        .await;
        match classification {
            Ok((Some(_), generation, true)) => {
                LocalAuthorityResult::DurableFactEstablished(Ok(Some(receipt(generation))))
            }
            Ok((None, _, false)) => LocalAuthorityResult::DurableFactEstablished(Err(failure)),
            _ => LocalAuthorityResult::DurableFactUnclassified,
        }
    }
}
