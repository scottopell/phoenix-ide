//! Persistence for the re-runnable Close (ADR-300, REQ-WL-002f, REQ-BED-029).
//!
//! Close retains no operation state: these reads describe the aggregate as it
//! is now, and the finish transaction moves it to History with its outcome.

use std::path::PathBuf;

use chrono::Utc;
use phoenix_core::domain::close::ProductConversationId;
use phoenix_core::domain::db_schema::MessageContent;
use phoenix_core::work_scope::WorkScopeId;
use sqlx::{Row, Sqlite, Transaction};

use crate::close_foundation::read_topology_tx;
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
    /// A Close attempt from the retained-operation model still fences the aggregate.
    LegacyAttemptActive {
        attempt_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RerunnableCloseFinish {
    Closed {
        archived_conversation_ids: Vec<String>,
    },
    AlreadyHistory,
}

enum Lifecycle {
    Open,
    History,
    LegacyAttemptActive(String),
}

async fn lifecycle_tx(
    tx: &mut Transaction<'_, Sqlite>,
    product: &ProductConversationId,
) -> DbResult<Lifecycle> {
    let lifecycle: Option<String> = sqlx::query_scalar(
        "SELECT ordinary_lifecycle FROM product_conversations WHERE id = ?1 AND kind = 'ordinary'",
    )
    .bind(product.as_str())
    .fetch_optional(&mut **tx)
    .await?;
    match lifecycle.as_deref() {
        None => return Err(DbError::CloseFoundationNotFound(product.to_string())),
        Some("history") => return Ok(Lifecycle::History),
        Some(_) => {}
    }
    let legacy: Option<String> = sqlx::query_scalar(
        "SELECT attempt_id FROM close_obligations
         WHERE product_conversation_id = ?1
           AND (phase <> 'completed' OR close_outcome = 'close_incomplete')",
    )
    .bind(product.as_str())
    .fetch_optional(&mut **tx)
    .await?;
    Ok(legacy.map_or(Lifecycle::Open, Lifecycle::LegacyAttemptActive))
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
        match lifecycle_tx(&mut tx, product).await? {
            Lifecycle::History => return Ok(RerunnableCloseLookup::History),
            Lifecycle::LegacyAttemptActive(attempt_id) => {
                return Ok(RerunnableCloseLookup::LegacyAttemptActive { attempt_id })
            }
            Lifecycle::Open => {}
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
    /// Returns [`DbError`] when a retained-operation Close attempt fences the
    /// aggregate, the aggregate is missing, or persistence fails.
    pub async fn finish_rerunnable_close(
        &self,
        product: &ProductConversationId,
        latest_transcript_id: &str,
        outcome: &str,
    ) -> DbResult<RerunnableCloseFinish> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        match lifecycle_tx(&mut tx, product).await? {
            Lifecycle::History => return Ok(RerunnableCloseFinish::AlreadyHistory),
            Lifecycle::LegacyAttemptActive(attempt_id) => {
                return Err(DbError::CloseFoundationConflict(format!(
                    "Close attempt {attempt_id} still fences ProductConversation {product}"
                )))
            }
            Lifecycle::Open => {}
        }
        let now = Utc::now().to_rfc3339();
        let sequence: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(sequence_id), 0) + 1 FROM messages WHERE conversation_id = ?1",
        )
        .bind(latest_transcript_id)
        .fetch_one(&mut *tx)
        .await?;
        let content = serde_json::to_string(&MessageContent::system(outcome).to_stored_json())
            .map_err(|error| DbError::Serialization(error.to_string()))?;
        sqlx::query(
            "INSERT INTO messages (message_id, conversation_id, sequence_id, message_type, content, created_at)
             VALUES (?1, ?2, ?3, 'system', ?4, ?5)",
        )
        .bind(format!("close-outcome:{}", uuid::Uuid::new_v4()))
        .bind(latest_transcript_id)
        .bind(sequence)
        .bind(content)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        let archived_conversation_ids: Vec<String> = sqlx::query_scalar(
            "UPDATE conversations SET archived = 1, updated_at = ?2
             WHERE product_conversation_id = ?1 RETURNING id",
        )
        .bind(product.as_str())
        .bind(&now)
        .fetch_all(&mut *tx)
        .await?;
        sqlx::query(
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
