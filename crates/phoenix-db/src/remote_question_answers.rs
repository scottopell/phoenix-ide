//! One receipt per remote Coordinator tool call that answered a question.
//!
//! A receipt binds the call to the exact request it carried, so an exact retry
//! replays, and a different request under the same call is a conflict rather
//! than a replay of an answer that was never given.

use sqlx::Row as _;

use crate::{Database, DbError, DbResult, FederationSendAuthority, TaskDecisionSourceKey};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionAnswerClaim {
    pub source: TaskDecisionSourceKey,
    pub request_sha256: [u8; 32],
    pub target_transcript_id: String,
    pub question_request_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionAnswerReceipt {
    pub source: TaskDecisionSourceKey,
    pub request_sha256: [u8; 32],
    pub target_transcript_id: String,
    pub question_request_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuestionAnswerClaimOutcome {
    Claimed,
    /// The same call already claimed this exact request.
    Replay(QuestionAnswerReceipt),
    /// The same call claimed a different request.
    Conflict(QuestionAnswerReceipt),
}

fn receipt_from_row(row: &sqlx::sqlite::SqliteRow) -> DbResult<QuestionAnswerReceipt> {
    let stored: Vec<u8> = row.try_get("request_sha256")?;
    let request_sha256: [u8; 32] = stored
        .try_into()
        .map_err(|_| DbError::Serialization("request fingerprint is not 32 bytes".into()))?;
    Ok(QuestionAnswerReceipt {
        source: TaskDecisionSourceKey {
            instance_id: row.try_get("source_instance_id")?,
            transcript_id: row.try_get("source_transcript_id")?,
            message_id: row.try_get("source_message_id")?,
            tool_use_id: row.try_get("source_tool_use_id")?,
        },
        request_sha256,
        target_transcript_id: row.try_get("target_transcript_id")?,
        question_request_id: row.try_get("question_request_id")?,
    })
}

const SELECT_BY_SOURCE: &str = "SELECT * FROM remote_question_answers
     WHERE source_instance_id = ?1 AND source_transcript_id = ?2
       AND source_message_id = ?3 AND source_tool_use_id = ?4";

impl Database {
    /// The receipt this tool call left, if any, after proving the caller's
    /// enrollment in the same transaction.
    ///
    /// # Errors
    /// Returns `FederationSendAuthorityInactive` for an inactive caller, or a
    /// database error.
    pub async fn question_answer_receipt(
        &self,
        authority: &FederationSendAuthority,
        source: &TaskDecisionSourceKey,
    ) -> DbResult<Option<QuestionAnswerReceipt>> {
        let mut tx = self.pool().begin().await?;
        crate::federation_enrollment::require_federation_send_authority_tx(&mut tx, authority)
            .await?;
        let row = sqlx::query(SELECT_BY_SOURCE)
            .bind(&source.instance_id)
            .bind(&source.transcript_id)
            .bind(&source.message_id)
            .bind(&source.tool_use_id)
            .fetch_optional(&mut *tx)
            .await?;
        row.as_ref().map(receipt_from_row).transpose()
    }

    /// Claim a call's answer before it is applied.
    ///
    /// # Errors
    /// Returns `FederationSendAuthorityInactive` for an inactive caller, or a
    /// database error.
    pub async fn claim_question_answer(
        &self,
        authority: &FederationSendAuthority,
        claim: &QuestionAnswerClaim,
    ) -> DbResult<QuestionAnswerClaimOutcome> {
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        crate::federation_enrollment::require_federation_send_authority_tx(&mut tx, authority)
            .await?;
        let prior = sqlx::query(SELECT_BY_SOURCE)
            .bind(&claim.source.instance_id)
            .bind(&claim.source.transcript_id)
            .bind(&claim.source.message_id)
            .bind(&claim.source.tool_use_id)
            .fetch_optional(&mut *tx)
            .await?;
        if let Some(row) = prior {
            let receipt = receipt_from_row(&row)?;
            return Ok(if receipt.request_sha256 == claim.request_sha256 {
                QuestionAnswerClaimOutcome::Replay(receipt)
            } else {
                QuestionAnswerClaimOutcome::Conflict(receipt)
            });
        }
        sqlx::query(
            "INSERT INTO remote_question_answers
             (source_instance_id, source_transcript_id, source_message_id, source_tool_use_id,
              request_sha256, target_transcript_id, question_request_id, claimed_at_us)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .bind(&claim.source.instance_id)
        .bind(&claim.source.transcript_id)
        .bind(&claim.source.message_id)
        .bind(&claim.source.tool_use_id)
        .bind(claim.request_sha256.as_slice())
        .bind(&claim.target_transcript_id)
        .bind(&claim.question_request_id)
        .bind(phoenix_time::utc_now().timestamp_micros())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(QuestionAnswerClaimOutcome::Claimed)
    }

    /// Drop a claim whose answer was refused, so the call can be retried.
    ///
    /// # Errors
    /// Returns a database error.
    pub async fn release_question_answer(&self, source: &TaskDecisionSourceKey) -> DbResult<()> {
        sqlx::query(
            "DELETE FROM remote_question_answers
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
    use phoenix_core::domain::instance_identity::{FederationCredentialVerifier, InstanceId};

    fn claim(call: &str, sha: u8) -> QuestionAnswerClaim {
        QuestionAnswerClaim {
            source: TaskDecisionSourceKey {
                instance_id: "instance".into(),
                transcript_id: "coordinator".into(),
                message_id: "assistant".into(),
                tool_use_id: call.into(),
            },
            request_sha256: [sha; 32],
            target_transcript_id: "target".into(),
            question_request_id: "request".into(),
        }
    }

    async fn database() -> (Database, FederationSendAuthority, InstanceId) {
        let db = Database::open_in_memory().await.unwrap();
        db.create_conversation("target", "target", "/tmp", true, None, None)
            .await
            .unwrap();
        let caller = InstanceId::new();
        let verifier = FederationCredentialVerifier::from_bearer(b"peer-credential");
        db.replace_federation_enrollment(caller, &"remote caller".parse().unwrap(), &verifier)
            .await
            .unwrap();
        (db, FederationSendAuthority::new(caller, verifier), caller)
    }

    #[tokio::test]
    async fn a_call_replays_its_exact_request_and_conflicts_with_any_other() {
        let (db, authority, _caller) = database().await;
        let first = claim("call-1", 1);
        assert_eq!(
            db.claim_question_answer(&authority, &first).await.unwrap(),
            QuestionAnswerClaimOutcome::Claimed
        );
        assert!(matches!(
            db.claim_question_answer(&authority, &first).await.unwrap(),
            QuestionAnswerClaimOutcome::Replay(_)
        ));
        assert!(matches!(
            db.claim_question_answer(&authority, &claim("call-1", 2))
                .await
                .unwrap(),
            QuestionAnswerClaimOutcome::Conflict(_)
        ));
        let receipt = db
            .question_answer_receipt(&authority, &first.source)
            .await
            .unwrap()
            .expect("the receipt is readable by its caller");
        assert_eq!(receipt.request_sha256, [1; 32]);
        db.release_question_answer(&first.source).await.unwrap();
        assert!(db
            .question_answer_receipt(&authority, &first.source)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn a_revoked_caller_can_neither_claim_nor_read_a_receipt() {
        let (db, authority, caller) = database().await;
        let first = claim("call-1", 1);
        db.claim_question_answer(&authority, &first).await.unwrap();
        db.revoke_federation_enrollment(caller).await.unwrap();
        assert!(matches!(
            db.claim_question_answer(&authority, &claim("call-2", 1))
                .await,
            Err(DbError::FederationSendAuthorityInactive)
        ));
        assert!(matches!(
            db.question_answer_receipt(&authority, &first.source).await,
            Err(DbError::FederationSendAuthorityInactive)
        ));
    }

    #[tokio::test]
    async fn the_current_transcript_is_read_only_for_an_active_enrollment() {
        let (db, authority, caller) = database().await;
        let product = db
            .get_conversation("target")
            .await
            .unwrap()
            .product_conversation_id;
        let read = db
            .federated_current_transcript(&authority, &product)
            .await
            .unwrap();
        assert_eq!(read.id, "target");
        db.revoke_federation_enrollment(caller).await.unwrap();
        assert!(matches!(
            db.federated_current_transcript(&authority, &product).await,
            Err(DbError::FederationSendAuthorityInactive)
        ));
    }
}
