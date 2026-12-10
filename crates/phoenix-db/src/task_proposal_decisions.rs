//! One receipt per Coordinator decision on a pending task proposal.
//!
//! A receipt claims a source tool call and the exact proposal occurrence in one
//! transaction, so a retry of the same call replays, a different request under
//! the same call conflicts, and a second call cannot decide the same occurrence.

use phoenix_core::domain::task_approval::DecisionKind;
use sqlx::Row as _;

use crate::{Database, DbError, DbResult, FederationSendAuthority};

/// Identity of the Coordinator tool call that made the decision. A local call
/// carries this instance's id; a remote call carries the authenticated caller's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskDecisionSourceKey {
    pub instance_id: String,
    pub transcript_id: String,
    pub message_id: String,
    pub tool_use_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskDecisionClaim {
    pub source: TaskDecisionSourceKey,
    pub request_sha256: [u8; 32],
    pub target_product_conversation_id: String,
    pub target_transcript_id: String,
    pub proposal_message_id: String,
    pub proposal_tool_use_id: String,
    pub body_sha256: String,
    pub decision: DecisionKind,
}

/// A decision receipt as it was claimed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskDecisionReceipt {
    pub source: TaskDecisionSourceKey,
    pub target_product_conversation_id: String,
    pub target_transcript_id: String,
    pub proposal_message_id: String,
    pub proposal_tool_use_id: String,
    pub body_sha256: String,
    pub decision: DecisionKind,
    pub claimed_at_us: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskDecisionClaimOutcome {
    /// This call now owns the decision for the occurrence.
    Claimed,
    /// The exact same request was claimed before.
    Replay(TaskDecisionReceipt),
    /// The same source call previously claimed a different request.
    Conflict(TaskDecisionReceipt),
    /// A different source call already decided this occurrence.
    OccurrenceDecided(TaskDecisionReceipt),
}

fn receipt_from_row(row: &sqlx::sqlite::SqliteRow) -> DbResult<TaskDecisionReceipt> {
    let label: String = row.try_get("decision")?;
    let decision = DecisionKind::parse(&label)
        .ok_or_else(|| DbError::Serialization(format!("unknown task decision {label}")))?;
    Ok(TaskDecisionReceipt {
        source: TaskDecisionSourceKey {
            instance_id: row.try_get("source_instance_id")?,
            transcript_id: row.try_get("source_transcript_id")?,
            message_id: row.try_get("source_message_id")?,
            tool_use_id: row.try_get("source_tool_use_id")?,
        },
        target_product_conversation_id: row.try_get("target_product_conversation_id")?,
        target_transcript_id: row.try_get("target_transcript_id")?,
        proposal_message_id: row.try_get("proposal_message_id")?,
        proposal_tool_use_id: row.try_get("proposal_tool_use_id")?,
        body_sha256: row.try_get("body_sha256")?,
        decision,
        claimed_at_us: row.try_get("claimed_at_us")?,
    })
}

impl Database {
    /// Claim a decision. `authority` is `Some` for a remote caller and is
    /// checked in the same transaction, so a revoked peer never claims.
    pub async fn claim_task_proposal_decision(
        &self,
        authority: Option<&FederationSendAuthority>,
        claim: &TaskDecisionClaim,
    ) -> DbResult<TaskDecisionClaimOutcome> {
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        if let Some(authority) = authority {
            crate::federation_enrollment::require_federation_send_authority_tx(&mut tx, authority)
                .await?;
        }
        let prior = sqlx::query(
            "SELECT *, request_sha256 AS stored_sha256 FROM task_proposal_decisions
             WHERE source_instance_id = ?1 AND source_transcript_id = ?2
               AND source_message_id = ?3 AND source_tool_use_id = ?4",
        )
        .bind(&claim.source.instance_id)
        .bind(&claim.source.transcript_id)
        .bind(&claim.source.message_id)
        .bind(&claim.source.tool_use_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(row) = prior {
            let stored: Vec<u8> = row.try_get("stored_sha256")?;
            let receipt = receipt_from_row(&row)?;
            return Ok(if stored == claim.request_sha256 {
                TaskDecisionClaimOutcome::Replay(receipt)
            } else {
                TaskDecisionClaimOutcome::Conflict(receipt)
            });
        }
        let taken = sqlx::query(
            "SELECT * FROM task_proposal_decisions
             WHERE target_transcript_id = ?1 AND proposal_message_id = ?2
               AND proposal_tool_use_id = ?3",
        )
        .bind(&claim.target_transcript_id)
        .bind(&claim.proposal_message_id)
        .bind(&claim.proposal_tool_use_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(row) = taken {
            return Ok(TaskDecisionClaimOutcome::OccurrenceDecided(
                receipt_from_row(&row)?,
            ));
        }
        sqlx::query(
            "INSERT INTO task_proposal_decisions
             (source_instance_id, source_transcript_id, source_message_id, source_tool_use_id,
              request_sha256, target_product_conversation_id, target_transcript_id,
              proposal_message_id, proposal_tool_use_id, body_sha256, decision, claimed_at_us)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        )
        .bind(&claim.source.instance_id)
        .bind(&claim.source.transcript_id)
        .bind(&claim.source.message_id)
        .bind(&claim.source.tool_use_id)
        .bind(claim.request_sha256.as_slice())
        .bind(&claim.target_product_conversation_id)
        .bind(&claim.target_transcript_id)
        .bind(&claim.proposal_message_id)
        .bind(&claim.proposal_tool_use_id)
        .bind(&claim.body_sha256)
        .bind(claim.decision.as_str())
        .bind(chrono::Utc::now().timestamp_micros())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(TaskDecisionClaimOutcome::Claimed)
    }

    /// Drop a claim whose decision the runtime refused, so the occurrence stays
    /// decidable. Only the claiming call's own receipt is removed.
    pub async fn release_task_proposal_decision(
        &self,
        source: &TaskDecisionSourceKey,
    ) -> DbResult<()> {
        sqlx::query(
            "DELETE FROM task_proposal_decisions
             WHERE source_instance_id = ?1 AND source_transcript_id = ?2
               AND source_message_id = ?3 AND source_tool_use_id = ?4",
        )
        .bind(&source.instance_id)
        .bind(&source.transcript_id)
        .bind(&source.message_id)
        .bind(&source.tool_use_id)
        .execute(self.pool())
        .await?;
        Ok(())
    }
}
