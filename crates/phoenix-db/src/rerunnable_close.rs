//! Persistence for the re-runnable Close (ADR-300, REQ-WL-002f, REQ-BED-029).
//!
//! Close retains no operation state: these reads describe the aggregate as it
//! is now, and the finish transaction moves it to History with its outcome.

use std::path::PathBuf;

use chrono::Utc;
use phoenix_core::domain::close::ProductConversationId;
use phoenix_core::domain::db_schema::{InputOrigin, Message, MessageContent, MessageType};
use phoenix_core::work_scope::WorkScopeId;
use sqlx::{Row, Sqlite, Transaction};

use crate::product_admission::read_topology_tx;
use crate::{Database, DbError, DbResult};

/// One active `WorkScope` attached to a participant of the aggregate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RerunnableCloseScope {
    pub scope: WorkScopeId,
    /// Present only for an allocated Git worktree environment.
    pub worktree_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RerunnableCloseTarget {
    pub latest_transcript_id: String,
    /// Every transcript row and subordinate conversation of the aggregate.
    pub participant_ids: Vec<String>,
    /// Participants whose creation job has not reached a terminal status.
    pub creating_ids: Vec<String>,
    pub scopes: Vec<RerunnableCloseScope>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RerunnableCloseLookup {
    Open(RerunnableCloseTarget),
    History,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RerunnableCloseFinish {
    Closed {
        archived_conversation_ids: Vec<String>,
    },
    AlreadyHistory,
}

/// A retained-operation Close attempt never fences a re-runnable Close: the
/// new Close runs from current state and supersedes it (ADR-300).
async fn in_history_tx(
    tx: &mut Transaction<'_, Sqlite>,
    product: &ProductConversationId,
) -> DbResult<bool> {
    let lifecycle: Option<String> = sqlx::query_scalar(
        "SELECT ordinary_lifecycle FROM product_conversations WHERE id = ?1 AND kind = 'ordinary'",
    )
    .bind(product.as_str())
    .fetch_optional(&mut **tx)
    .await?;
    match lifecycle.as_deref() {
        None => Err(DbError::CloseFoundationNotFound(product.to_string())),
        Some(lifecycle) => Ok(lifecycle == "history"),
    }
}

impl Database {
    /// The aggregate's current participants and attached `WorkScope`s.
    ///
    /// # Errors
    /// Returns [`DbError`] when the ordinary `ProductConversation` does not
    /// exist or persistence fails.
    pub async fn rerunnable_close_target(
        &self,
        product: &ProductConversationId,
    ) -> DbResult<RerunnableCloseLookup> {
        let mut tx = self.pool.begin().await?;
        if in_history_tx(&mut tx, product).await? {
            return Ok(RerunnableCloseLookup::History);
        }
        let topology = read_topology_tx(&mut tx, product)
            .await?
            .ok_or_else(|| DbError::CloseFoundationNotFound(product.to_string()))?;
        let participant_ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM conversations WHERE product_conversation_id = ?1 ORDER BY created_at, id",
        )
        .bind(product.as_str())
        .fetch_all(&mut *tx)
        .await?;
        let creating_ids: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT job.conversation_id FROM conversation_creation_jobs job
             JOIN conversations conversation ON conversation.id = job.conversation_id
             WHERE conversation.product_conversation_id = ?1
               AND job.status NOT IN ('ready', 'failed', 'cancelled')
             ORDER BY job.conversation_id",
        )
        .bind(product.as_str())
        .fetch_all(&mut *tx)
        .await?;
        let rows = sqlx::query(
            "SELECT DISTINCT scope.id, scope.environment_kind, scope.worktree_path
             FROM conversations conversation
             JOIN work_scopes scope ON scope.id = conversation.work_scope_id
             WHERE conversation.product_conversation_id = ?1 AND scope.lifecycle = 'active'
             ORDER BY scope.id",
        )
        .bind(product.as_str())
        .fetch_all(&mut *tx)
        .await?;
        let mut scopes = Vec::with_capacity(rows.len());
        for row in rows {
            let scope = WorkScopeId::parse(row.try_get::<String, _>("id")?)
                .map_err(|error| DbError::Serialization(error.to_string()))?;
            let worktree_path = (row.try_get::<String, _>("environment_kind")?
                == "allocated_worktree")
                .then(|| row.try_get::<Option<String>, _>("worktree_path"))
                .transpose()?
                .flatten()
                .map(PathBuf::from);
            scopes.push(RerunnableCloseScope {
                scope,
                worktree_path,
            });
        }
        tx.commit().await?;
        Ok(RerunnableCloseLookup::Open(RerunnableCloseTarget {
            latest_transcript_id: topology.latest.id,
            participant_ids,
            creating_ids,
            scopes,
        }))
    }

    /// Move the aggregate to History with its Close outcome message, in one
    /// transaction.
    ///
    /// # Errors
    /// Returns [`DbError`] when the aggregate is missing or persistence fails.
    pub async fn finish_rerunnable_close(
        &self,
        product: &ProductConversationId,
        latest_transcript_id: &str,
        outcome: &str,
    ) -> DbResult<RerunnableCloseFinish> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if in_history_tx(&mut tx, product).await? {
            return Ok(RerunnableCloseFinish::AlreadyHistory);
        }
        let now = Utc::now();
        let sequence: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(sequence_id), 0) + 1 FROM messages WHERE conversation_id = ?1",
        )
        .bind(latest_transcript_id)
        .fetch_one(&mut *tx)
        .await?;
        let outcome = Message {
            message_id: format!("close-outcome:{}", uuid::Uuid::new_v4()),
            origin: InputOrigin::UnknownHistorical,
            conversation_id: latest_transcript_id.to_owned(),
            sequence_id: sequence,
            message_type: MessageType::System,
            content: MessageContent::system(outcome),
            display_data: None,
            usage_data: None,
            created_at: now,
        };
        crate::insert_message_tx(&mut tx, &outcome).await?;
        let archived_conversation_ids: Vec<String> = crate::list_write::query_scalar(
            "UPDATE conversations SET archived = 1, updated_at = ?2
             WHERE product_conversation_id = ?1 RETURNING id",
        )
        .bind(product.as_str())
        .bind(now.to_rfc3339())
        .fetch_all(&mut *tx)
        .await?;
        crate::list_write::query(
            "UPDATE product_conversations SET ordinary_lifecycle = 'history'
             WHERE id = ?1 AND kind = 'ordinary' AND ordinary_lifecycle = 'open'",
        )
        .bind(product.as_str())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(RerunnableCloseFinish::Closed {
            archived_conversation_ids,
        })
    }
}

#[cfg(test)]
mod tests;
