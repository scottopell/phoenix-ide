//! Persistence for the re-runnable Close (ADR-300, REQ-WL-002f, REQ-BED-029).
//!
//! Close retains no operation state: these reads describe the aggregate as it
//! is now, and the finish transaction moves it to History with its outcome.

use std::collections::BTreeMap;
use std::path::PathBuf;

use phoenix_core::domain::close::ProductConversationId;
use phoenix_core::domain::db_schema::{InputOrigin, Message, MessageContent, MessageType};
use phoenix_core::domain::sm_state::ConvState;
use phoenix_core::work_scope::{
    WorkScopeId, WorkScopeRetirementOutcome, WorkScopeRetirementPrecondition,
};
use sqlx::{Row, Sqlite, Transaction};

use crate::product_admission::read_topology_tx;
use crate::product_creation::{ProjectManagedRetirementLookup, ProjectManagedRetirementTarget};
use crate::{Database, DbError, DbResult};

/// One active `WorkScope` attached to a participant of the aggregate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RerunnableCloseScope {
    pub scope: WorkScopeId,
    /// Present only for an allocated Git worktree environment.
    pub worktree_path: Option<PathBuf>,
    /// Project-managed root inventory, keyed by its managed-root ordinal.
    /// Empty when this scope has no managed retirement inventory.
    pub managed_roots: Vec<(i64, ProjectManagedRetirementTarget)>,
}

/// Caller-reported retirement of one managed root. The database compares this
/// witness with its bound inventory; it does not verify filesystem effects.
#[derive(Clone)]
pub struct ManagedRootRetirementReceipt {
    pub scope: WorkScopeId,
    pub ordinal: i64,
    pub witness: ProjectManagedRetirementTarget,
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

async fn validate_scope_retirement_tx(
    database: &Database,
    tx: &mut Transaction<'_, Sqlite>,
    product: &ProductConversationId,
    expected: &RerunnableCloseTarget,
    proofs: &[WorkScopeRetirementPrecondition],
) -> DbResult<()> {
    let actual: Vec<String> = sqlx::query_scalar("SELECT s.id FROM work_scopes s WHERE s.lifecycle = 'active' AND (EXISTS(SELECT 1 FROM conversations c WHERE c.work_scope_id = s.id AND c.product_conversation_id = ?1) OR EXISTS(SELECT 1 FROM product_conversation_work_scopes m WHERE m.work_scope_id = s.id AND m.product_conversation_id = ?1)) ORDER BY s.id")
        .bind(product.as_str()).fetch_all(&mut **tx).await?;
    let mut inspected: Vec<String> = expected
        .scopes
        .iter()
        .map(|scope| scope.scope.as_str().to_owned())
        .collect();
    let mut proven: Vec<String> = proofs
        .iter()
        .map(|proof| proof.scope_id().as_str().to_owned())
        .collect();
    inspected.sort();
    proven.sort();
    if actual != inspected || actual != proven {
        return Err(DbError::CloseFoundationConflict(
            "Close scope inventory changed or runtime proof missing".into(),
        ));
    }
    for id in &actual {
        let scope = WorkScopeId::parse(id.clone())
            .map_err(|error| DbError::Serialization(error.to_string()))?;
        let expected_roots = expected
            .scopes
            .iter()
            .find(|candidate| candidate.scope == scope)
            .map(|candidate| &candidate.managed_roots)
            .ok_or_else(|| {
                DbError::CloseFoundationConflict(format!(
                    "scope {id} is absent from the inspected Close inventory"
                ))
            })?;
        let current_roots = match database
            .bound_project_managed_retirement_targets(tx, product, &scope)
            .await?
        {
            ProjectManagedRetirementLookup::Absent => Vec::new(),
            ProjectManagedRetirementLookup::Complete(roots) => roots,
            ProjectManagedRetirementLookup::Inconsistent => {
                return Err(DbError::CloseFoundationConflict(format!(
                    "scope {id} has inconsistent Project-managed retirement inventory"
                )));
            }
        };
        if &current_roots != expected_roots {
            return Err(DbError::CloseFoundationConflict(format!(
                "scope {id} Project-managed retirement inventory changed before Close"
            )));
        }
        let invalid: bool = sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM product_conversation_work_scopes WHERE work_scope_id = ?1 AND product_conversation_id = ?2) OR EXISTS(SELECT 1 FROM conversations WHERE work_scope_id = ?1 AND product_conversation_id <> ?2 AND archived = 0) OR EXISTS(SELECT 1 FROM coordinator_work_scope WHERE work_scope_id = ?1) OR EXISTS(SELECT 1 FROM product_conversation_work_scope_repairs WHERE work_scope_id = ?1)")
            .bind(id).bind(product.as_str()).fetch_one(&mut **tx).await?;
        if invalid {
            return Err(DbError::CloseFoundationConflict(format!(
                "scope {id} has foreign or missing ownership"
            )));
        }
    }
    Ok(())
}

fn validate_managed_retirement_receipts(
    scopes: &[RerunnableCloseScope],
    receipts: &[ManagedRootRetirementReceipt],
) -> DbResult<()> {
    let mut remaining = BTreeMap::new();
    for receipt in receipts {
        let key = (receipt.scope.as_str(), receipt.ordinal);
        if remaining.insert(key, &receipt.witness).is_some() {
            return Err(DbError::CloseFoundationConflict(format!(
                "duplicate managed retirement receipt for scope {} ordinal {}",
                key.0, key.1
            )));
        }
    }
    for scope in scopes {
        for (ordinal, target) in &scope.managed_roots {
            if target.registration.is_none()
                || remaining.remove(&(scope.scope.as_str(), *ordinal)) != Some(target)
            {
                return Err(DbError::CloseFoundationConflict(format!(
                    "missing or stale managed retirement receipt for scope {} ordinal {ordinal}",
                    scope.scope
                )));
            }
        }
    }
    if !remaining.is_empty() {
        return Err(DbError::CloseFoundationConflict(
            "unexpected managed retirement receipt outside Close inventory".into(),
        ));
    }
    Ok(())
}

async fn reject_mapping_only_scope_tx(
    tx: &mut Transaction<'_, Sqlite>,
    product: &ProductConversationId,
) -> DbResult<()> {
    let mapping_only_scope: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM product_conversation_work_scopes mapping JOIN work_scopes scope ON scope.id = mapping.work_scope_id AND scope.lifecycle = 'active' WHERE mapping.product_conversation_id = ?1 AND NOT EXISTS(SELECT 1 FROM conversations participant WHERE participant.product_conversation_id = mapping.product_conversation_id AND participant.work_scope_id = mapping.work_scope_id))")
        .bind(product.as_str()).fetch_one(&mut **tx).await?;
    if mapping_only_scope {
        return Err(DbError::CloseFoundationConflict(
            "Close scope mapping has no attached runtime participant".into(),
        ));
    }

    Ok(())
}

async fn validate_close_scope_bindings_tx(
    database: &Database,
    tx: &mut Transaction<'_, Sqlite>,
    product: &ProductConversationId,
) -> DbResult<()> {
    reject_mapping_only_scope_tx(tx, product).await?;
    let active_scopes: Vec<String> = sqlx::query_scalar("SELECT scope.id FROM work_scopes scope WHERE scope.lifecycle = 'active' AND (EXISTS(SELECT 1 FROM conversations participant WHERE participant.product_conversation_id = ?1 AND participant.work_scope_id = scope.id) OR EXISTS(SELECT 1 FROM product_conversation_work_scopes mapping WHERE mapping.product_conversation_id = ?1 AND mapping.work_scope_id = scope.id)) ORDER BY scope.id")
        .bind(product.as_str()).fetch_all(&mut **tx).await?;
    for scope_id in active_scopes {
        let scope = WorkScopeId::parse(scope_id)
            .map_err(|error| DbError::Serialization(error.to_string()))?;
        if !matches!(
            database
                .bound_project_managed_retirement_targets(tx, product, &scope)
                .await?,
            ProjectManagedRetirementLookup::Absent
        ) {
            return Err(DbError::CloseFoundationConflict(format!(
                "scope {} has Project-managed retirement inventory that Close cannot retire",
                scope.as_str()
            )));
        }
    }
    Ok(())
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
        reject_mapping_only_scope_tx(&mut tx, product).await?;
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
            "SELECT scope.id, scope.environment_kind, scope.worktree_path
             FROM work_scopes scope
             WHERE scope.lifecycle = 'active'
               AND (EXISTS(SELECT 1 FROM conversations conversation
                           WHERE conversation.product_conversation_id = ?1
                             AND conversation.work_scope_id = scope.id)
                    OR EXISTS(SELECT 1 FROM product_conversation_work_scopes mapping
                              WHERE mapping.product_conversation_id = ?1
                                AND mapping.work_scope_id = scope.id))
             ORDER BY scope.id",
        )
        .bind(product.as_str())
        .fetch_all(&mut *tx)
        .await?;
        let mut scopes = Vec::with_capacity(rows.len());
        for row in rows {
            let scope = WorkScopeId::parse(row.try_get::<String, _>("id")?)
                .map_err(|error| DbError::Serialization(error.to_string()))?;
            let managed_roots = match self
                .bound_project_managed_retirement_targets(&mut tx, product, &scope)
                .await?
            {
                ProjectManagedRetirementLookup::Absent => Vec::new(),
                ProjectManagedRetirementLookup::Complete(roots) => roots,
                ProjectManagedRetirementLookup::Inconsistent => {
                    return Err(DbError::CloseFoundationConflict(format!(
                        "scope {} has inconsistent Project-managed retirement inventory",
                        scope.as_str()
                    )));
                }
            };
            let worktree_path = (row.try_get::<String, _>("environment_kind")?
                == "allocated_worktree")
                .then(|| row.try_get::<Option<String>, _>("worktree_path"))
                .transpose()?
                .flatten()
                .map(PathBuf::from);
            scopes.push(RerunnableCloseScope {
                scope,
                worktree_path,
                managed_roots,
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

    /// Finalize an inspected aggregate and its exact runtime-inventoried scopes atomically.
    /// The caller must hold the aggregate admission fence through inspection and this call.
    /// This ordinary entrypoint refuses all Project-managed retirement inventory.
    ///
    /// # Errors
    /// Returns [`DbError`] when the aggregate changed, scope retirement is refused, or persistence fails.
    pub async fn finish_rerunnable_close_with_retirement(
        &self,
        product: &ProductConversationId,
        expected: &RerunnableCloseTarget,
        proofs: Vec<WorkScopeRetirementPrecondition>,
        outcome: &str,
    ) -> DbResult<RerunnableCloseFinish> {
        self.finish_rerunnable_close_with_receipts(product, expected, proofs, &[], outcome)
            .await
    }

    /// Fixture-only handoff to the retirement finalizer. The caller must hold the admission
    /// fence and supply one receipt per retired managed root, in addition to runtime proofs.
    /// Matching metadata here neither verifies host retirement nor records durable intent.
    ///
    /// # Errors
    /// Returns [`DbError`] on a receipt mismatch or any ordinary finalization failure.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn finish_rerunnable_close_with_managed_receipts_for_fixture(
        &self,
        product: &ProductConversationId,
        expected: &RerunnableCloseTarget,
        proofs: Vec<WorkScopeRetirementPrecondition>,
        managed_receipts: &[ManagedRootRetirementReceipt],
        outcome: &str,
    ) -> DbResult<RerunnableCloseFinish> {
        self.finish_rerunnable_close_with_receipts(
            product,
            expected,
            proofs,
            managed_receipts,
            outcome,
        )
        .await
    }

    async fn finish_rerunnable_close_with_receipts(
        &self,
        product: &ProductConversationId,
        expected: &RerunnableCloseTarget,
        proofs: Vec<WorkScopeRetirementPrecondition>,
        managed_receipts: &[ManagedRootRetirementReceipt],
        outcome: &str,
    ) -> DbResult<RerunnableCloseFinish> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if in_history_tx(&mut tx, product).await? {
            return Ok(RerunnableCloseFinish::AlreadyHistory);
        }
        let topology = read_topology_tx(&mut tx, product)
            .await?
            .ok_or_else(|| DbError::CloseFoundationNotFound(product.to_string()))?;
        if topology.latest.id != expected.latest_transcript_id {
            return Err(DbError::CloseFoundationConflict(
                "latest transcript changed before Close".into(),
            ));
        }
        let participants: Vec<String> = sqlx::query_scalar("SELECT id FROM conversations WHERE product_conversation_id = ?1 ORDER BY created_at, id")
            .bind(product.as_str()).fetch_all(&mut *tx).await?;
        if participants != expected.participant_ids || !expected.creating_ids.is_empty() {
            return Err(DbError::CloseFoundationConflict(
                "Close participant topology changed or creation is active".into(),
            ));
        }
        let creating: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM conversation_creation_jobs job JOIN conversations c ON c.id = job.conversation_id WHERE c.product_conversation_id = ?1 AND job.status NOT IN ('ready', 'failed', 'cancelled'))")
            .bind(product.as_str()).fetch_one(&mut *tx).await?;
        if creating {
            return Err(DbError::CloseFoundationConflict(
                "participant creation is active".into(),
            ));
        }
        reject_mapping_only_scope_tx(&mut tx, product).await?;
        validate_scope_retirement_tx(self, &mut tx, product, expected, &proofs).await?;
        // The inspected scopes and full managed witnesses now equal the writer's inventory.
        validate_managed_retirement_receipts(&expected.scopes, managed_receipts)?;
        let children = sqlx::query("SELECT id, state FROM conversations WHERE product_conversation_id = ?1 AND runtime_role = 'sub_agent' AND archived = 0")
            .bind(product.as_str()).fetch_all(&mut *tx).await?;
        for child in children {
            let state: ConvState = serde_json::from_str(&child.try_get::<String, _>("state")?)
                .map_err(|e| DbError::Serialization(e.to_string()))?;
            if !state.is_terminal() {
                return Err(DbError::CloseFoundationConflict(format!(
                    "active child {}",
                    child.try_get::<String, _>("id")?
                )));
            }
        }
        let now = phoenix_time::utc_now();
        let mut archived_conversation_ids: Vec<String> = crate::list_write::query_scalar(
            "UPDATE conversations SET archived = 1, updated_at = ?2 WHERE product_conversation_id = ?1 RETURNING id")
            .bind(product.as_str()).bind(now.to_rfc3339()).fetch_all(&mut *tx).await?;
        archived_conversation_ids.sort();
        for proof in proofs {
            match Self::retire_work_scope_lifecycle_tx(&mut tx, proof, "closed").await? {
                WorkScopeRetirementOutcome::Retired => {}
                other @ (WorkScopeRetirementOutcome::AlreadyRetired
                | WorkScopeRetirementOutcome::Blocked(_)) => {
                    return Err(DbError::CloseFoundationConflict(format!(
                        "scope retirement refused: {other:?}"
                    )));
                }
            }
        }
        let sequence: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(sequence_id), 0) + 1 FROM messages WHERE conversation_id = ?1",
        )
        .bind(&expected.latest_transcript_id)
        .fetch_one(&mut *tx)
        .await?;
        let message = Message {
            message_id: format!("close-outcome:{}", uuid::Uuid::new_v4()),
            origin: InputOrigin::UnknownHistorical,
            conversation_id: expected.latest_transcript_id.clone(),
            sequence_id: sequence,
            message_type: MessageType::System,
            content: MessageContent::system(outcome),
            display_data: None,
            usage_data: None,
            created_at: now,
        };
        crate::insert_message_tx(&mut tx, &message).await?;
        let updated = crate::list_write::query("UPDATE product_conversations SET ordinary_lifecycle = 'history' WHERE id = ?1 AND kind = 'ordinary' AND ordinary_lifecycle = 'open'")
            .bind(product.as_str()).execute(&mut *tx).await?;
        if updated.rows_affected() != 1 {
            return Err(DbError::CloseFoundationConflict(
                "aggregate changed before History".into(),
            ));
        }
        tx.commit().await?;
        Ok(RerunnableCloseFinish::Closed {
            archived_conversation_ids,
        })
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
        let topology = read_topology_tx(&mut tx, product)
            .await?
            .ok_or_else(|| DbError::CloseFoundationNotFound(product.to_string()))?;
        if topology.latest.id != latest_transcript_id {
            return Err(DbError::CloseFoundationConflict(format!(
                "latest transcript changed from {latest_transcript_id} to {} before Close finalization",
                topology.latest.id
            )));
        }
        let latest_transcript_is_member: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                 SELECT 1 FROM conversations
                 WHERE id = ?2 AND product_conversation_id = ?1
             )",
        )
        .bind(product.as_str())
        .bind(latest_transcript_id)
        .fetch_one(&mut *tx)
        .await?;
        if !latest_transcript_is_member {
            return Err(DbError::CloseFoundationConflict(format!(
                "latest transcript {latest_transcript_id} is not a participant of {product}"
            )));
        }
        validate_close_scope_bindings_tx(self, &mut tx, product).await?;
        let now = phoenix_time::utc_now();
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
        let mut archived_conversation_ids: Vec<String> = crate::list_write::query_scalar(
            "UPDATE conversations SET archived = 1, updated_at = ?2
             WHERE product_conversation_id = ?1
             RETURNING id",
        )
        .bind(product.as_str())
        .bind(now.to_rfc3339())
        .fetch_all(&mut *tx)
        .await?;
        archived_conversation_ids.sort();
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
