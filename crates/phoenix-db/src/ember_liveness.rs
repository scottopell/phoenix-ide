//! One reconciliation allowance for the Global Ember product, not for a transcript.
mod coverage;
#[cfg(test)]
mod tests;

pub use coverage::LivenessBlocker;
use phoenix_core::domain::{
    db_schema::{InputOriginKind, SourceToolCall},
    reminder::ReminderTimestampUs,
    sm_state::ConvState,
};
use sqlx::{Sqlite, SqliteConnection, Transaction};

use crate::{workflow::LocalAuthorityResult, Database, DbError, DbResult};

pub const QUIESCENCE_TOOL_NAME: &str = "set_ember_quiescence";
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
    #[serde(rename = "wait")]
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
    Stopped,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LivenessSuppression {
    NoAllowance,
    Done,
    Waiting,
    Stopped,
    Failed,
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
            Ok(candidate) => {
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
            Err(reason) => LivenessObservation::Suppressed(reason),
        };
        read.commit().await?;
        Ok(observation)
    }

    /// Bind a sleep declaration to the execution that issued the exact tool call.
    /// The caller supplies the assistant and invocation from trusted execution context.
    pub async fn declare_ember_quiescence(
        &self,
        transcript: &str,
        call: &SourceToolCall,
        disposition: Quiescence,
    ) -> LocalAuthorityResult<DbResult<bool>> {
        let mut tx = match self.pool.begin_with("BEGIN IMMEDIATE").await {
            Ok(tx) => tx,
            Err(error) => return LocalAuthorityResult::DurableFactEstablished(Err(error.into())),
        };
        let result = quiesce(&mut tx, transcript, call, disposition).await;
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

async fn observe_allowance(
    conn: &mut SqliteConnection,
) -> DbResult<Result<LivenessCandidate, LivenessSuppression>> {
    use LivenessSuppression::{Done, Failed, NoAllowance, Spent, Stopped, Waiting};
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
        return Ok(Err(NoAllowance));
    };
    Ok(match String::as_str(&disposition) {
        "available" => Ok(LivenessCandidate {
            transcript_id,
            product_id,
            source_message_id,
            input_nonce,
            model,
            access_plan,
        }),
        "done" => Err(Done),
        "waiting" => Err(Waiting),
        "spent" => Err(Spent),
        "stopped" => Err(Stopped),
        "failed" => Err(Failed),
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
    if !matches!(observe_allowance(tx).await?, Ok(ref current) if current == expected) {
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
    call: &SourceToolCall,
    disposition: Quiescence,
) -> DbResult<bool> {
    let Some(product) = current_product(tx, transcript).await? else {
        return Ok(false);
    };
    let json: Option<String> = sqlx::query_scalar(
        "SELECT state FROM conversations WHERE id = ?1 AND state_kind = 'tool_executing'",
    )
    .bind(transcript)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(json) = json else {
        return Ok(false);
    };
    let phase: ConvState =
        serde_json::from_str(&json).map_err(|error| DbError::Serialization(error.to_string()))?;
    let ConvState::ToolExecuting {
        current_tool,
        remaining_tools,
        assistant_message,
        ..
    } = phase
    else {
        return Ok(false);
    };
    // ToolExecuting owns the assistant until the tool round checkpoints it into messages.
    if assistant_message.message_id != call.message_id
        || !std::iter::once(&current_tool)
            .chain(&remaining_tools)
            .any(|tool| tool.id == call.tool_use_id && tool.name() == QUIESCENCE_TOOL_NAME)
    {
        return Ok(false);
    }
    let Some(WorkSource {
        message_id: source,
        origin,
    }) = live_work_source_tx(tx, transcript).await?
    else {
        return Ok(false);
    };
    if is_genuine_origin(&origin) {
        write_disposition(tx, &product, &source, disposition.as_sql(), false).await?;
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
) -> DbResult<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT p.id FROM conversations c JOIN product_conversations p ON p.id = c.product_conversation_id
         WHERE c.id = ?1 AND p.kind = 'coordinator' AND c.parent_conversation_id IS NULL
           AND c.archived = 0 AND c.coordinator_head = 1 AND c.continued_in_conv_id IS NULL",
    ).bind(transcript).fetch_optional(conn).await?)
}

struct WorkSource {
    message_id: String,
    origin: String,
}

async fn live_work_source_tx(
    tx: &mut Transaction<'_, Sqlite>,
    transcript: &str,
) -> DbResult<Option<WorkSource>> {
    let row = sqlx::query_as(
        "SELECT m.message_id, m.origin_kind
         FROM (
             SELECT canonical_message_id AS message_id FROM durable_turns
               WHERE conversation_id = ?1 AND owns_conversation = 1
             UNION ALL SELECT message_id FROM steering_execution_occurrences
               WHERE conversation_id = ?1 AND source_kind IN ('steering','interaction_response')
         ) work JOIN messages m ON m.message_id = work.message_id
         WHERE m.conversation_id = ?1
           AND NOT EXISTS (SELECT 1 FROM execution_cancel_observations stop WHERE stop.conversation_id = ?1)
           AND NOT EXISTS (
             SELECT 1 FROM durable_turns d JOIN direct_turn_terminal_obligations o ON o.turn_id = d.turn_id
             WHERE d.conversation_id = ?1 AND d.owns_conversation = 1 AND o.expected_generation = d.generation
         ) ORDER BY m.sequence_id DESC LIMIT 1",
    ).bind(transcript).fetch_optional(&mut **tx).await?;
    Ok(row.map(|(message_id, origin)| WorkSource { message_id, origin }))
}

pub(crate) async fn settle_compacted_work_tx(
    tx: &mut Transaction<'_, Sqlite>,
    transcript: &str,
) -> DbResult<()> {
    let Some(product) = current_product(tx, transcript).await? else {
        return Ok(());
    };
    if let Some(work) = live_work_source_tx(tx, transcript).await? {
        if is_genuine_origin(&work.origin) {
            write_disposition(tx, &product, &work.message_id, "failed", false).await?;
        }
    }
    Ok(())
}

async fn write_disposition(
    tx: &mut Transaction<'_, Sqlite>,
    product: &str,
    source: &str,
    disposition: &str,
    preserve_same_work: bool,
) -> DbResult<()> {
    sqlx::query("INSERT INTO ember_liveness_allowances(product_conversation_id, source_message_id, input_nonce, disposition)
                 VALUES (?1, ?2, lower(hex(randomblob(16))), ?3) ON CONFLICT(product_conversation_id) DO UPDATE SET
                    input_nonce = CASE WHEN source_message_id = excluded.source_message_id THEN input_nonce ELSE excluded.input_nonce END,
                    source_message_id = excluded.source_message_id, disposition = excluded.disposition
                 WHERE (NOT ?4 OR source_message_id <> excluded.source_message_id)
                   AND NOT EXISTS (
                       SELECT 1 FROM messages retained JOIN messages settling
                         ON settling.message_id = excluded.source_message_id
                           AND settling.conversation_id = retained.conversation_id
                       WHERE retained.message_id = ember_liveness_allowances.source_message_id
                         AND retained.sequence_id > settling.sequence_id
                   )")
        .bind(product).bind(source).bind(disposition).bind(preserve_same_work).execute(&mut **tx).await?;
    Ok(())
}

pub(crate) async fn settle_tx(
    tx: &mut Transaction<'_, Sqlite>,
    transcript: &str,
    source: Option<&str>,
    settlement: Settlement,
) -> DbResult<()> {
    let Some(product) = current_product(tx, transcript).await? else {
        return Ok(());
    };
    match settlement {
        Settlement::Completed => earn_from_source_tx(tx, &product, transcript, source).await,
        Settlement::Stopped | Settlement::Failed => {
            if let Some(source) = source {
                let disposition = if settlement == Settlement::Stopped {
                    "stopped"
                } else {
                    "failed"
                };
                write_disposition(tx, &product, source, disposition, false).await?;
            }
            Ok(())
        }
    }
}

async fn earn_from_source_tx(
    tx: &mut Transaction<'_, Sqlite>,
    product: &str,
    transcript: &str,
    source: Option<&str>,
) -> DbResult<()> {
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
        write_disposition(tx, product, source, "available", true).await?;
    }
    Ok(())
}
