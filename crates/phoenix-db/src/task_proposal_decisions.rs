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
    pub request_sha256: [u8; 32],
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
    let stored: Vec<u8> = row.try_get("request_sha256")?;
    let request_sha256: [u8; 32] = stored
        .try_into()
        .map_err(|_| DbError::Serialization("request fingerprint is not 32 bytes".into()))?;
    let label: String = row.try_get("decision")?;
    let decision = DecisionKind::parse(&label)
        .ok_or_else(|| DbError::Serialization(format!("unknown task decision {label}")))?;
    Ok(TaskDecisionReceipt {
        request_sha256,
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
    ///
    /// # Errors
    /// Returns `FederationSendAuthorityInactive` for an inactive caller, or a
    /// database error.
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
            "SELECT * FROM task_proposal_decisions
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
            let receipt = receipt_from_row(&row)?;
            return Ok(if receipt.request_sha256 == claim.request_sha256 {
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
        .bind(phoenix_time::utc_now().timestamp_micros())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(TaskDecisionClaimOutcome::Claimed)
    }

    /// The receipt this tool call left, if any. `authority` is `Some` for a remote
    /// caller and is checked in the same transaction.
    ///
    /// # Errors
    /// Returns `FederationSendAuthorityInactive` for an inactive caller, or a
    /// database error.
    pub async fn task_proposal_decision_receipt(
        &self,
        authority: Option<&FederationSendAuthority>,
        source: &TaskDecisionSourceKey,
    ) -> DbResult<Option<TaskDecisionReceipt>> {
        let mut tx = self.pool().begin().await?;
        if let Some(authority) = authority {
            crate::federation_enrollment::require_federation_send_authority_tx(&mut tx, authority)
                .await?;
        }
        let row = sqlx::query(
            "SELECT * FROM task_proposal_decisions
             WHERE source_instance_id = ?1 AND source_transcript_id = ?2
               AND source_message_id = ?3 AND source_tool_use_id = ?4",
        )
        .bind(&source.instance_id)
        .bind(&source.transcript_id)
        .bind(&source.message_id)
        .bind(&source.tool_use_id)
        .fetch_optional(&mut *tx)
        .await?;
        row.as_ref().map(receipt_from_row).transpose()
    }

    /// Drop a claim whose decision the runtime refused, so the occurrence stays
    /// decidable. Only the claiming call's own receipt is removed.
    ///
    /// # Errors
    /// Returns a database error.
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

#[cfg(test)]
mod tests {
    use super::*;

    fn claim(call: &str, sha: u8, proposal: &str) -> TaskDecisionClaim {
        TaskDecisionClaim {
            source: TaskDecisionSourceKey {
                instance_id: "instance".into(),
                transcript_id: "coordinator".into(),
                message_id: "assistant".into(),
                tool_use_id: call.into(),
            },
            request_sha256: [sha; 32],
            target_product_conversation_id: "product".into(),
            target_transcript_id: "target".into(),
            proposal_message_id: proposal.into(),
            proposal_tool_use_id: "tool".into(),
            body_sha256: "a".repeat(64),
            decision: DecisionKind::Reject,
        }
    }

    async fn database() -> Database {
        let db = Database::open_in_memory().await.unwrap();
        db.create_conversation("target", "target", "/tmp", true, None, None)
            .await
            .unwrap();
        db
    }

    #[tokio::test]
    async fn a_claim_replays_conflicts_and_is_exclusive_per_occurrence() {
        let db = database().await;
        let first = claim("call-1", 1, "proposal-1");
        assert_eq!(
            db.claim_task_proposal_decision(None, &first).await.unwrap(),
            TaskDecisionClaimOutcome::Claimed
        );
        assert!(matches!(
            db.claim_task_proposal_decision(None, &first).await.unwrap(),
            TaskDecisionClaimOutcome::Replay(receipt) if receipt.decision == DecisionKind::Reject
        ));
        assert!(matches!(
            db.claim_task_proposal_decision(None, &claim("call-1", 2, "proposal-1"))
                .await
                .unwrap(),
            TaskDecisionClaimOutcome::Conflict(_)
        ));
        assert!(matches!(
            db.claim_task_proposal_decision(None, &claim("call-2", 1, "proposal-1"))
                .await
                .unwrap(),
            TaskDecisionClaimOutcome::OccurrenceDecided(_)
        ));
        assert_eq!(
            db.claim_task_proposal_decision(None, &claim("call-2", 1, "proposal-2"))
                .await
                .unwrap(),
            TaskDecisionClaimOutcome::Claimed
        );
    }

    #[tokio::test]
    async fn releasing_a_claim_reopens_the_occurrence() {
        let db = database().await;
        let first = claim("call-1", 1, "proposal-1");
        db.claim_task_proposal_decision(None, &first).await.unwrap();
        db.release_task_proposal_decision(&first.source)
            .await
            .unwrap();
        assert_eq!(
            db.claim_task_proposal_decision(None, &claim("call-2", 1, "proposal-1"))
                .await
                .unwrap(),
            TaskDecisionClaimOutcome::Claimed
        );
    }

    #[tokio::test]
    async fn a_receipt_requires_a_real_target_transcript_and_is_removed_with_it() {
        let db = database().await;
        let mut orphan = claim("call-1", 1, "proposal-1");
        orphan.target_transcript_id = "missing".into();
        assert!(db
            .claim_task_proposal_decision(None, &orphan)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn a_revoked_or_unknown_peer_cannot_claim() {
        let db = database().await;
        let authority = FederationSendAuthority::new(
            phoenix_core::domain::instance_identity::InstanceId::new(),
            phoenix_core::domain::instance_identity::FederationCredentialVerifier::from_bearer(
                b"unenrolled",
            ),
        );
        assert!(matches!(
            db.claim_task_proposal_decision(Some(&authority), &claim("call-1", 1, "proposal-1"))
                .await,
            Err(DbError::FederationSendAuthorityInactive)
        ));
    }
}
