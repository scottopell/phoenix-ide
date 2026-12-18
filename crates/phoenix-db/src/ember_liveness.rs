//! One reconciliation allowance for the Global Ember product, not for a transcript.
mod coverage;
#[cfg(test)]
mod tests;

pub use coverage::LivenessBlocker;
use phoenix_core::domain::{db_schema::InputOriginKind, reminder::ReminderTimestampUs};
use sqlx::{Sqlite, SqliteConnection, Transaction};

use crate::{workflow::LocalAuthorityResult, Database, DbError, DbResult};

pub const INPUT_PREFIX: &str = "ember-liveness:";
#[must_use]
pub fn is_reserved_input_id(id: &str) -> bool {
    id.starts_with(INPUT_PREFIX) || id.contains(":ember-liveness:")
}

/// An advisory snapshot. The allowance and its coverage are checked again when spent.
#[derive(Debug, PartialEq, Eq)]
pub struct LivenessCandidate {
    pub(crate) transcript_id: String,
    pub(crate) product_id: String,
    source_message_id: String,
    input_nonce: String,
    pub(crate) model: Option<String>,
    pub(crate) access_plan: Option<String>,
}

impl LivenessCandidate {
    #[must_use]
    pub fn transcript_id(&self) -> &str {
        &self.transcript_id
    }

    #[must_use]
    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    #[must_use]
    pub fn access_plan(&self) -> Option<&str> {
        self.access_plan.as_deref()
    }

    #[must_use]
    pub fn input_id(&self) -> String {
        format!("{INPUT_PREFIX}{}", self.input_nonce)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Quiescence {
    Done,
    Waiting,
}

impl Quiescence {
    const fn as_sql(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Waiting => "waiting",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Settlement {
    Completed,
    HandedOff,
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LivenessSuppression {
    NoAllowance,
    Done,
    Waiting,
    Stopped,
    Spent,
}

pub enum LivenessObservation {
    Suppressed(LivenessSuppression),
    Covered(LivenessBlocker),
    Eligible(LivenessCandidate),
}

fn is_genuine_origin(label: &str) -> bool {
    use InputOriginKind::{
        CoordinatorQuestionReply, InternalConversation, RemoteApi, RemoteConversation,
        RemoteCoordinator, ScheduledReminder, SlackGateway, SubAgentTask, SubscriptionEvent,
        SystemGenerated, UnknownHistorical, UserApi,
    };
    match InputOriginKind::from_label(label) {
        Some(
            UserApi
            | InternalConversation
            | SlackGateway
            | RemoteApi
            | RemoteConversation
            | RemoteCoordinator
            | SubscriptionEvent
            | ScheduledReminder
            | CoordinatorQuestionReply,
        ) => true,
        Some(SystemGenerated | UnknownHistorical | SubAgentTask) | None => false,
    }
}

impl Database {
    /// Discover the available allowance without creating Ember or starting a write transaction.
    ///
    /// # Errors
    /// Returns a database error if the snapshot cannot be read.
    pub async fn observe_ember_liveness(
        &self,
        now: ReminderTimestampUs,
        remote_enabled: bool,
    ) -> DbResult<LivenessObservation> {
        let mut read = self.pool.begin().await?;
        let observation = match observe_allowance(&mut read).await? {
            LivenessObservation::Eligible(candidate) => {
                match coverage::coverage(
                    &mut read,
                    &candidate.product_id,
                    &candidate.transcript_id,
                    now,
                    remote_enabled,
                )
                .await?
                {
                    Some(blocker) => LivenessObservation::Covered(blocker),
                    None => LivenessObservation::Eligible(candidate),
                }
            }
            other => other,
        };
        read.commit().await?;
        Ok(observation)
    }

    /// Bind a sleep declaration to the execution that issued the exact tool call.
    /// The caller supplies the assistant message from trusted execution context.
    pub async fn declare_ember_quiescence(
        &self,
        transcript: &str,
        assistant_message: &str,
        disposition: Quiescence,
    ) -> LocalAuthorityResult<DbResult<bool>> {
        let mut tx = match self.pool.begin_with("BEGIN IMMEDIATE").await {
            Ok(tx) => tx,
            Err(error) => return LocalAuthorityResult::DurableFactEstablished(Err(error.into())),
        };
        let result = quiesce(&mut tx, transcript, assistant_message, disposition).await;
        if result.is_err() {
            return if tx.rollback().await.is_ok() {
                LocalAuthorityResult::DurableFactEstablished(result)
            } else {
                LocalAuthorityResult::DurableFactUnclassified
            };
        }
        if let Err(error) = tx.commit().await {
            tracing::error!(%error, "Ember liveness quiescence commit unclassified");
            return LocalAuthorityResult::DurableFactUnclassified;
        }
        if matches!(result, Ok(true)) {
            tracing::debug!(?disposition, "Ember declared intentional quiescence");
        }
        LocalAuthorityResult::DurableFactEstablished(result)
    }
}

async fn observe_allowance(conn: &mut SqliteConnection) -> DbResult<LivenessObservation> {
    let row = sqlx::query_as(
        "SELECT c.id, a.product_conversation_id, a.source_message_id, a.input_nonce, c.model, c.access_plan, a.disposition
         FROM ember_liveness_allowances a
         JOIN conversations c ON c.product_conversation_id = a.product_conversation_id
         JOIN product_conversations p ON p.id = a.product_conversation_id
         WHERE p.kind = 'coordinator' AND c.coordinator_head = 1 AND c.archived = 0
           AND c.continued_in_conv_id IS NULL AND c.parent_conversation_id IS NULL",
    )
    .fetch_optional(conn)
    .await?;
    use LivenessObservation::{Eligible, Suppressed};
    use LivenessSuppression::{Done, NoAllowance, Spent, Stopped, Waiting};
    let Some((
        transcript_id,
        product_id,
        source_message_id,
        input_nonce,
        model,
        access_plan,
        disposition,
    )) = row
    else {
        return Ok(Suppressed(NoAllowance));
    };
    Ok(match String::as_str(&disposition) {
        "available" => Eligible(LivenessCandidate {
            transcript_id,
            product_id,
            source_message_id,
            input_nonce,
            model,
            access_plan,
        }),
        "done" => Suppressed(Done),
        "waiting" => Suppressed(Waiting),
        "spent" => Suppressed(Spent),
        "stopped" => Suppressed(Stopped),
        other => {
            return Err(DbError::Serialization(format!(
                "unknown Ember liveness allowance disposition {other}"
            )))
        }
    })
}

pub(crate) async fn spend_tx(
    tx: &mut Transaction<'_, Sqlite>,
    expected: &LivenessCandidate,
    now: ReminderTimestampUs,
    remote_enabled: bool,
) -> DbResult<()> {
    if !matches!(observe_allowance(tx).await?, LivenessObservation::Eligible(ref current) if current == expected)
    {
        return Err(DbError::EmberLivenessStale);
    }
    if let Some(reason) = coverage::coverage(
        tx,
        &expected.product_id,
        &expected.transcript_id,
        now,
        remote_enabled,
    )
    .await?
    {
        return Err(DbError::EmberLivenessBlocked(reason));
    }
    sqlx::query("UPDATE ember_liveness_allowances SET disposition = 'spent' WHERE product_conversation_id = ?1")
        .bind(&expected.product_id).execute(&mut **tx).await?;
    Ok(())
}

async fn quiesce(
    tx: &mut Transaction<'_, Sqlite>,
    transcript: &str,
    assistant_message: &str,
    disposition: Quiescence,
) -> DbResult<bool> {
    let Some(product) = current_product(tx, transcript, false).await? else {
        return Ok(false);
    };
    // A newer materialized input fences a delayed call; a queued input will get its own settlement.
    let work: Option<(String, String)> = sqlx::query_as(
        "SELECT m.message_id, m.origin_kind
         FROM messages m JOIN messages assistant ON assistant.message_id = ?2
         WHERE m.conversation_id = ?1 AND assistant.conversation_id = ?1
           AND assistant.message_type = 'agent' AND m.sequence_id < assistant.sequence_id
           AND (EXISTS (SELECT 1 FROM durable_turns d
                 WHERE d.conversation_id = ?1 AND d.owns_conversation = 1
                   AND d.canonical_message_id = m.message_id
                   AND NOT EXISTS (SELECT 1 FROM direct_turn_terminal_obligations o WHERE o.turn_id = d.turn_id))
                OR EXISTS (SELECT 1 FROM steering_execution_occurrences s
                 WHERE s.conversation_id = ?1 AND s.message_id = m.message_id
                   AND s.source_kind IN ('steering','interaction_response')))
           AND NOT EXISTS (SELECT 1 FROM durable_turns next
                 JOIN messages input ON input.message_id = next.canonical_message_id
                 WHERE next.conversation_id = ?1 AND next.owns_conversation = 1
                   AND input.sequence_id >= assistant.sequence_id)
           AND NOT EXISTS (SELECT 1 FROM steering_execution_occurrences next
                 JOIN messages input ON input.message_id = next.message_id
                 WHERE next.conversation_id = ?1 AND input.sequence_id >= assistant.sequence_id)
         ORDER BY m.sequence_id DESC LIMIT 1",
    )
    .bind(transcript).bind(assistant_message).fetch_optional(&mut **tx).await?;
    let Some((source, origin)) = work else {
        return Ok(false);
    };
    if is_genuine_origin(&origin) {
        write_disposition(tx, &product, &source, disposition.as_sql()).await?;
    } else {
        sqlx::query(
            "UPDATE ember_liveness_allowances SET disposition = ?2
                    WHERE product_conversation_id = ?1 AND disposition = 'available'",
        )
        .bind(&product)
        .bind(disposition.as_sql())
        .execute(&mut **tx)
        .await?;
    }
    Ok(true)
}

async fn current_product(
    conn: &mut SqliteConnection,
    transcript: &str,
    handed_off: bool,
) -> DbResult<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT p.id FROM conversations c JOIN product_conversations p ON p.id = c.product_conversation_id
         WHERE c.id = ?1 AND p.kind = 'coordinator' AND c.parent_conversation_id IS NULL
           AND c.archived = 0 AND (c.coordinator_head = 1 AND c.continued_in_conv_id IS NULL
                OR ?2 AND EXISTS (SELECT 1 FROM conversations successor
                        WHERE successor.id = c.continued_in_conv_id AND successor.coordinator_head = 1
                          AND successor.product_conversation_id = p.id))",
    ).bind(transcript).bind(handed_off).fetch_optional(conn).await?)
}

async fn write_disposition(
    tx: &mut Transaction<'_, Sqlite>,
    product: &str,
    source: &str,
    disposition: &str,
) -> DbResult<()> {
    sqlx::query("INSERT INTO ember_liveness_allowances(product_conversation_id, source_message_id, input_nonce, disposition)
                 VALUES (?1, ?2, lower(hex(randomblob(16))), ?3) ON CONFLICT(product_conversation_id) DO UPDATE SET
                    input_nonce = CASE WHEN source_message_id = excluded.source_message_id THEN input_nonce ELSE excluded.input_nonce END,
                    source_message_id = excluded.source_message_id, disposition = excluded.disposition")
        .bind(product).bind(source).bind(disposition).execute(&mut **tx).await?;
    Ok(())
}

pub(crate) async fn settle_tx(
    tx: &mut Transaction<'_, Sqlite>,
    transcript: &str,
    source: Option<&str>,
    settlement: Settlement,
) -> DbResult<()> {
    let Some(product) =
        current_product(tx, transcript, settlement == Settlement::HandedOff).await?
    else {
        return Ok(());
    };
    if settlement == Settlement::Stopped {
        let count = sqlx::query(
            "UPDATE ember_liveness_allowances SET disposition = 'stopped'
                     WHERE product_conversation_id = ?1 AND disposition = 'available'",
        )
        .bind(&product)
        .execute(&mut **tx)
        .await?
        .rows_affected();
        if count != 0 {
            tracing::debug!("Ember liveness suppressed by non-successful execution settlement");
        }
        return Ok(());
    }
    let Some(source) = source else {
        return Ok(());
    };
    let origin: Option<String> = sqlx::query_scalar(
        "SELECT origin_kind FROM messages WHERE message_id = ?1 AND conversation_id = ?2",
    )
    .bind(source)
    .bind(transcript)
    .fetch_optional(&mut **tx)
    .await?;
    if origin.as_deref().is_some_and(is_genuine_origin) {
        // The exact occurrence may already have declared done/wait. Do not reset it.
        sqlx::query("INSERT INTO ember_liveness_allowances(product_conversation_id, source_message_id, input_nonce, disposition)
                    VALUES (?1, ?2, lower(hex(randomblob(16))), 'available') ON CONFLICT(product_conversation_id) DO UPDATE SET
                      source_message_id = excluded.source_message_id, input_nonce = excluded.input_nonce, disposition = excluded.disposition
                    WHERE ember_liveness_allowances.source_message_id <> excluded.source_message_id")
            .bind(&product).bind(source).execute(&mut **tx).await?;
    }
    Ok(())
}
